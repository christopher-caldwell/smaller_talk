import AVFoundation
import Foundation

// The Rust side owns commands, session identity and UI. This file owns the model, the PCM
// buffers and playback timing. Every command copies its inputs before returning, and every
// report carries the session it belongs to so the caller can ignore stale ones.

enum EngineError: Error {
    case model, synthesis, audio
    var message: String {
        switch self {
        case .model: return "The speech model could not be loaded. Check it in Settings."
        case .synthesis: return "The speech model could not generate audio."
        case .audio: return "Audio output is unavailable."
        }
    }
}

let sampleRate = 24_000.0
let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1)!

final class Kokoro {
    private let model: OpaquePointer
    let directory: String

    init(directory: String) throws {
        self.directory = directory
        let paths = ["model.onnx", "voices.bin", "tokens.txt"]
            .map { directory + "/" + $0 }
        guard paths.allSatisfy({ FileManager.default.isReadableFile(atPath: $0) }) else { throw EngineError.model }
        let strings = paths.map { strdup($0) }
        defer { strings.forEach { free($0) } }
        guard strings.allSatisfy({ $0 != nil }) else { throw EngineError.model }
        var config = SherpaOnnxOfflineTtsConfig()
        config.model.kokoro.model = UnsafePointer(strings[0]!)
        config.model.kokoro.voices = UnsafePointer(strings[1]!)
        config.model.kokoro.tokens = UnsafePointer(strings[2]!)
        config.model.kokoro.length_scale = 1
        config.model.num_threads = 4
        config.model.debug = 0
        config.max_num_sentences = 1
        config.silence_scale = 0.2
        let created = "cpu".withCString { provider in
            config.model.provider = provider
            return SherpaOnnxCreateOfflineTts(&config)
        }
        guard let created else { throw EngineError.model }
        model = created
    }

    deinit { SherpaOnnxDestroyOfflineTts(model) }

    func buffer(_ block: SpeechBlock, speaker: Int32, speed: Float) throws -> AVAudioPCMBuffer {
        var config = SherpaOnnxGenerationConfig()
        config.sid = speaker
        config.speed = speed
        config.silence_scale = 0.2
        // The text was prepared on this worker; Rust turns it into phonemes (loqui-g2p).
        guard let raw = block.text.withCString({ st_g2p_phonemize(speaker, $0) }) else { throw EngineError.model }
        defer { st_g2p_release(raw) }
        // sherpa-onnx splits long phoneme sequences at word or punctuation boundaries.
        let codes = String(cString: raw).unicodeScalars.map { Int32($0.value) }
        guard !codes.isEmpty else { throw EngineError.synthesis }
        var length = Int32(codes.count)
        let result = codes.withUnsafeBufferPointer { ptr in
            withUnsafePointer(to: &length) { len in
                config.phoneme_codepoints = ptr.baseAddress
                config.phoneme_codepoints_lens = len
                config.phoneme_codepoints_num_sentences = 1
                return SherpaOnnxOfflineTtsGenerateWithConfig(model, "", &config, nil, nil)
            }
        }
        guard let generated = result else { throw EngineError.synthesis }
        defer { SherpaOnnxDestroyOfflineTtsGeneratedAudio(generated) }
        let wave = generated.pointee
        guard wave.sample_rate == 24_000, wave.n > 0, let samples = wave.samples else { throw EngineError.synthesis }
        let count = Int(wave.n)
        let frames = count + Int(block.pause * sampleRate)
        guard let output = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames)),
              let destination = output.floatChannelData?[0] else { throw EngineError.audio }
        output.frameLength = AVAudioFrameCount(frames)
        destination.update(from: samples, count: count)
        destination.advanced(by: count).update(repeating: 0, count: frames - count)
        return output
    }
}

typealias EventCallback = @convention(c) (UnsafeMutableRawPointer?, UInt64, Int32, Double, Double, UnsafePointer<CChar>?) -> Void

enum Kind: Int32 {
    case playing = 1, buffering = 2, progress = 3, progressDone = 4, finished = 5, failed = 6
    case previewFinished = 7, previewFailed = 8
}

struct Voice {
    let directory: String
    let speaker: Int32
    let speed: Float
    let digitByDigit: Bool
    let pronunciations: [String: String]
}

final class Reading {
    let session: UInt64
    let voice: Voice
    var blocks: [SpeechBlock] = []
    var prepared = false
    var buffers: [AVAudioPCMBuffer] = []
    var offsets: [AVAudioFramePosition] = [0]
    var generating = false
    var next = 0
    var queued = 0
    var anchor: AVAudioFramePosition = 0
    var position: AVAudioFramePosition = 0
    var token = UUID()
    var paused = false
    var started = false
    var buffering = false
    var lastReport: (AVAudioFramePosition, AVAudioFramePosition, Bool)?

    init(session: UInt64, voice: Voice) {
        self.session = session
        self.voice = voice
    }
    var available: AVAudioFramePosition { offsets.last! }
    var complete: Bool { prepared && buffers.count == blocks.count }
}

final class SpeechEngine {
    private let callback: EventCallback
    private let context: UnsafeMutableRawPointer?
    private let reportLock = NSLock()
    private var closed = false

    // `control` serializes all reading state. `worker` serializes inference and owns `kokoro`.
    private let control = DispatchQueue(label: "smaller-talk.speech.control")
    private let worker = DispatchQueue(label: "smaller-talk.speech.inference", qos: .userInitiated)
    private var kokoro: Kokoro? // Only touched on `worker`.

    private let audio = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let previewPlayer = AVAudioPlayerNode()
    private var reading: Reading? // Only touched on `control`.
    private var previewID: UInt64?
    private var timer: DispatchSourceTimer?

    init(callback: @escaping EventCallback, context: UnsafeMutableRawPointer?) {
        self.callback = callback
        self.context = context
        audio.attach(player)
        audio.connect(player, to: audio.mainMixerNode, format: format)
        audio.attach(previewPlayer)
        audio.connect(previewPlayer, to: audio.mainMixerNode, format: format)
    }

    /// Return only once no report is running or can start, so the caller may free its context.
    func close() {
        reportLock.lock()
        closed = true
        reportLock.unlock()
        control.sync {
            timer?.cancel()
            timer = nil
            reading = nil
            previewID = nil
            player.stop()
            previewPlayer.stop()
            audio.stop()
        }
        worker.sync { kokoro = nil; st_g2p_unload() }
    }

    private func report(_ session: UInt64, _ kind: Kind, _ a: Double = 0, _ b: Double = 0, _ message: String? = nil) {
        reportLock.lock()
        defer { reportLock.unlock() }
        guard !closed else { return }
        if let message {
            message.withCString { callback(context, session, kind.rawValue, a, b, $0) }
        } else {
            callback(context, session, kind.rawValue, a, b, nil)
        }
    }

    // MARK: Commands (callable from any thread)

    func read(session: UInt64, text: String, voice: Voice) {
        control.async {
            self.stopReading()
            let reading = Reading(session: session, voice: voice)
            self.reading = reading
            self.startTimer()
            self.worker.async {
                let blocks = MarkdownSpeech(pronunciations: voice.pronunciations, digitByDigit: voice.digitByDigit)
                    .blocks(text)
                self.control.async {
                    guard self.reading === reading else { return }
                    reading.blocks = blocks
                    reading.prepared = true
                    if blocks.isEmpty {
                        self.fail(reading, "There is no text to read.")
                    } else {
                        self.advance(reading)
                    }
                }
            }
        }
    }

    func pause(session: UInt64) {
        control.async {
            guard let reading = self.reading, reading.session == session, !reading.paused else { return }
            self.updatePosition(reading)
            reading.paused = true
            self.player.pause()
        }
    }

    func resume(session: UInt64) {
        control.async {
            guard let reading = self.reading, reading.session == session, reading.paused else { return }
            self.stopPreviewPlayback()
            reading.paused = false
            if reading.queued > 0 && self.audio.isRunning { self.player.play() }
            self.advance(reading)
        }
    }

    func seek(session: UInt64, seconds: Double) {
        control.async {
            guard let reading = self.reading, reading.session == session, reading.available > 0 else { return }
            let requested = AVAudioFramePosition((seconds * sampleRate).rounded())
            let position = min(max(0, requested), reading.available - 1)
            var low = 0
            var high = reading.buffers.count
            while low + 1 < high {
                let middle = (low + high) / 2
                if reading.offsets[middle] <= position { low = middle } else { high = middle }
            }
            // Completions from the old queue may still arrive; the new token makes them inert.
            reading.token = UUID()
            self.player.stop()
            reading.queued = 0
            reading.next = low
            reading.anchor = position
            reading.position = position
            self.advance(reading)
            self.reportProgress(reading, force: true)
        }
    }

    func stop(session: UInt64) {
        control.async {
            guard let reading = self.reading, reading.session == session else { return }
            self.stopReading()
        }
    }

    func preview(id: UInt64, text: String, prepareAsReply: Bool, voice: Voice) {
        control.async {
            self.stopPreviewPlayback()
            self.previewID = id
            self.worker.async {
                let result = Result { () -> AVAudioPCMBuffer in
                    let block: SpeechBlock
                    if prepareAsReply {
                        let blocks = MarkdownSpeech(pronunciations: voice.pronunciations, digitByDigit: voice.digitByDigit)
                            .blocks(text)
                        block = SpeechBlock(text: blocks.map(\.text).joined(separator: " "), pause: 0.1)
                    } else {
                        block = SpeechBlock(text: text, pause: 0.1)
                    }
                    return try self.synthesize(block, voice)
                }
                self.control.async {
                    guard self.previewID == id else { return }
                    do {
                        let buffer = try result.get()
                        if !self.audio.isRunning { try self.audio.start() }
                        self.previewPlayer.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { _ in
                            self.control.async {
                                guard self.previewID == id else { return }
                                self.stopPreviewPlayback()
                                self.report(id, .previewFinished)
                            }
                        }
                        self.previewPlayer.play()
                    } catch {
                        self.stopPreviewPlayback()
                        self.report(id, .previewFailed, 0, 0, Self.describe(error))
                    }
                }
            }
        }
    }

    func stopPreview(id: UInt64) {
        control.async {
            if self.previewID == id { self.stopPreviewPlayback() }
        }
    }

    /// Blocks until the model is released, so the caller may then delete its files. Call it
    /// from a background thread.
    func unload() {
        worker.sync {
            self.kokoro = nil
            st_g2p_unload()
        }
    }

    // MARK: State (only on `control`)

    private static func describe(_ error: Error) -> String {
        (error as? EngineError)?.message ?? "Audio output is unavailable."
    }

    private func stopPreviewPlayback() {
        guard previewID != nil else { return }
        previewID = nil
        previewPlayer.stop()
        if reading == nil { audio.stop() }
    }

    private func stopReading() {
        stopPreviewPlayback()
        timer?.cancel()
        timer = nil
        guard let reading else { return }
        reading.token = UUID()
        self.reading = nil
        player.stop()
        audio.stop()
    }

    private func fail(_ reading: Reading, _ message: String) {
        guard self.reading === reading else { return }
        stopReading()
        report(reading.session, .failed, 0, 0, message)
    }

    private func startTimer() {
        timer?.cancel()
        let source = DispatchSource.makeTimerSource(queue: control)
        source.schedule(deadline: .now() + .milliseconds(150), repeating: .milliseconds(150))
        source.setEventHandler { [weak self] in
            guard let self, let reading = self.reading else { return }
            self.updatePosition(reading)
            self.reportProgress(reading)
        }
        source.resume()
        timer = source
    }

    private func updatePosition(_ reading: Reading) {
        if player.isPlaying, let render = player.lastRenderTime,
           let sample = player.playerTime(forNodeTime: render) {
            reading.position = max(reading.position, min(reading.available, reading.anchor + sample.sampleTime))
        }
    }

    private func reportProgress(_ reading: Reading, force: Bool = false) {
        let state = (reading.position, reading.available, reading.complete)
        if !force, let last = reading.lastReport, last == state { return }
        reading.lastReport = state
        report(reading.session, reading.complete ? .progressDone : .progress,
               Double(reading.position) / sampleRate, Double(reading.available) / sampleRate)
    }

    /// Keep two buffers scheduled, generate ahead without waiting for playback, and finish only
    /// when generation is done and the scheduled audio has drained.
    private func advance(_ reading: Reading) {
        guard self.reading === reading, reading.prepared else { return }
        let token = reading.token
        do {
            while reading.queued < 2 && reading.next < reading.buffers.count {
                let index = reading.next
                let source = reading.buffers[index]
                let skip = reading.anchor - reading.offsets[index]
                var buffer = source
                if skip > 0 {
                    let count = source.frameLength - AVAudioFrameCount(skip)
                    guard let slice = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: count),
                          let output = slice.floatChannelData?[0],
                          let input = source.floatChannelData?[0] else { throw EngineError.audio }
                    slice.frameLength = count
                    output.update(from: input.advanced(by: Int(skip)), count: Int(count))
                    buffer = slice
                }
                if !audio.isRunning { try audio.start() }
                reading.next += 1
                reading.queued += 1
                player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self, weak reading] _ in
                    self?.control.async {
                        guard let self, let reading, self.reading === reading, reading.token == token else { return }
                        reading.queued -= 1
                        reading.position = max(reading.position, reading.offsets[index + 1])
                        if reading.queued == 0 {
                            // Reset the clock at an underrun so silence is never counted as speech.
                            self.player.stop()
                            reading.anchor = reading.offsets[index + 1]
                            reading.position = reading.anchor
                        }
                        self.advance(reading)
                    }
                }
            }
        } catch {
            fail(reading, Self.describe(error))
            return
        }
        if reading.queued > 0 {
            if !reading.paused && !player.isPlaying { player.play() }
            if !reading.started || reading.buffering {
                reading.started = true
                reading.buffering = false
                report(reading.session, .playing)
            }
        } else if reading.complete {
            let session = reading.session
            let frames = reading.available
            reportProgress(reading, force: true)
            stopReading()
            report(session, .finished, Double(frames) / sampleRate, 0)
            return
        } else if reading.started && !reading.buffering {
            reading.buffering = true
            report(reading.session, .buffering)
        }
        if !reading.complete && !reading.generating { generate(reading) }
        reportProgress(reading)
    }

    private func generate(_ reading: Reading) {
        reading.generating = true
        let index = reading.buffers.count
        let block = reading.blocks[index]
        worker.async {
            // Abandoned readings skip their remaining blocks.
            let current = self.control.sync { self.reading === reading }
            guard current else { return }
            let result = Result { try self.synthesize(block, reading.voice) }
            self.control.async {
                guard self.reading === reading else { return }
                reading.generating = false
                switch result {
                case .success(let buffer):
                    reading.offsets.append(reading.available + AVAudioFramePosition(buffer.frameLength))
                    reading.buffers.append(buffer)
                    self.advance(reading)
                case .failure(let error):
                    self.fail(reading, Self.describe(error))
                }
            }
        }
    }

    /// Runs on `worker`.
    private func synthesize(_ block: SpeechBlock, _ voice: Voice) throws -> AVAudioPCMBuffer {
        if kokoro?.directory != voice.directory { kokoro = nil }
        if kokoro == nil { kokoro = try Kokoro(directory: voice.directory) }
        guard let kokoro else { throw EngineError.model }
        return try kokoro.buffer(block, speaker: voice.speaker, speed: voice.speed)
    }
}

// MARK: C boundary

func makeVoice(_ directory: UnsafePointer<CChar>, _ speaker: Int32, _ speed: Int32,
                       _ digits: Int32, _ pronunciations: UnsafePointer<CChar>) -> Voice {
    var rules: [String: String] = [:]
    let json = Data(String(cString: pronunciations).utf8)
    if let pairs = (try? JSONSerialization.jsonObject(with: json)) as? [[String]] {
        for pair in pairs where pair.count == 2 { rules[pair[0]] = pair[1] }
    }
    return Voice(directory: String(cString: directory), speaker: speaker,
                 speed: Float(min(150, max(80, Int(speed)))) / 100, digitByDigit: digits != 0,
                 pronunciations: rules)
}

@_cdecl("st_speech_new")
func st_speech_new(_ callback: EventCallback, _ context: UnsafeMutableRawPointer?) -> UnsafeMutableRawPointer {
    Unmanaged.passRetained(SpeechEngine(callback: callback, context: context)).toOpaque()
}

/// Blocks until no report can run again, then releases the engine.
@_cdecl("st_speech_free")
func st_speech_free(_ engine: UnsafeMutableRawPointer) {
    let value = Unmanaged<SpeechEngine>.fromOpaque(engine).takeRetainedValue()
    value.close()
}

func engine(_ pointer: UnsafeMutableRawPointer) -> SpeechEngine {
    Unmanaged<SpeechEngine>.fromOpaque(pointer).takeUnretainedValue()
}

@_cdecl("st_speech_read")
func st_speech_read(_ pointer: UnsafeMutableRawPointer, _ session: UInt64, _ text: UnsafePointer<CChar>,
                           _ directory: UnsafePointer<CChar>, _ speaker: Int32, _ speed: Int32,
                           _ digits: Int32, _ pronunciations: UnsafePointer<CChar>) {
    engine(pointer).read(session: session, text: String(cString: text),
                         voice: makeVoice(directory, speaker, speed, digits, pronunciations))
}

@_cdecl("st_speech_pause")
func st_speech_pause(_ pointer: UnsafeMutableRawPointer, _ session: UInt64) {
    engine(pointer).pause(session: session)
}

@_cdecl("st_speech_resume")
func st_speech_resume(_ pointer: UnsafeMutableRawPointer, _ session: UInt64) {
    engine(pointer).resume(session: session)
}

@_cdecl("st_speech_seek")
func st_speech_seek(_ pointer: UnsafeMutableRawPointer, _ session: UInt64, _ seconds: Double) {
    engine(pointer).seek(session: session, seconds: seconds)
}

@_cdecl("st_speech_stop")
func st_speech_stop(_ pointer: UnsafeMutableRawPointer, _ session: UInt64) {
    engine(pointer).stop(session: session)
}

@_cdecl("st_speech_preview")
func st_speech_preview(_ pointer: UnsafeMutableRawPointer, _ id: UInt64, _ text: UnsafePointer<CChar>,
                              _ prepareAsReply: Int32, _ directory: UnsafePointer<CChar>, _ speaker: Int32,
                              _ speed: Int32, _ digits: Int32, _ pronunciations: UnsafePointer<CChar>) {
    engine(pointer).preview(id: id, text: String(cString: text), prepareAsReply: prepareAsReply != 0,
                            voice: makeVoice(directory, speaker, speed, digits, pronunciations))
}

@_cdecl("st_speech_stop_preview")
func st_speech_stop_preview(_ pointer: UnsafeMutableRawPointer, _ id: UInt64) {
    engine(pointer).stopPreview(id: id)
}

@_cdecl("st_speech_unload")
func st_speech_unload(_ pointer: UnsafeMutableRawPointer) {
    engine(pointer).unload()
}

/// The text the engine would speak for a reply, one block per line. Used by tests; it loads
/// no model and makes no sound. Release the result with `st_speech_release`.
@_cdecl("st_speech_prepare")
func st_speech_prepare(_ text: UnsafePointer<CChar>, _ digits: Int32,
                       _ pronunciations: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let voice = makeVoice(text, 0, 100, digits, pronunciations)
    let blocks = MarkdownSpeech(pronunciations: voice.pronunciations, digitByDigit: digits != 0)
        .blocks(String(cString: text))
    return strdup(blocks.map(\.text).joined(separator: "\n"))
}

@_cdecl("st_speech_release")
func st_speech_release(_ pointer: UnsafeMutablePointer<CChar>?) {
    free(pointer)
}
