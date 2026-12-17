import Foundation

struct SpeechBlock {
    let text: String
    let pause: Double
}

struct MarkdownSpeech {
    private let pronunciations: [String: String]
    private let technicalTerms: NSRegularExpression
    private let digitByDigit: Bool
    private static let numbers = try! NSRegularExpression(pattern: #"\b(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)*\b"#)
    private static let digitNames = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]

    /// `pronunciations` is the complete set of terms to respell. Terms match literally.
    init(pronunciations: [String: String] = [:], digitByDigit: Bool = false) {
        self.digitByDigit = digitByDigit
        self.pronunciations = pronunciations
        let terms = pronunciations.keys.sorted { $0.count > $1.count }
            .map { NSRegularExpression.escapedPattern(for: $0) }
        // A term is its own word: not preceded or followed by a letter, digit or underscore.
        let pattern = terms.isEmpty ? "(?!)" : #"(?<![\p{L}\p{N}_])("# + terms.joined(separator: "|") + #")(?![\p{L}\p{N}_])"#
        technicalTerms = try! NSRegularExpression(pattern: pattern)
    }
    private func replace(_ text: String, _ pattern: String, _ replacement: String) -> String {
        text.replacingOccurrences(of: pattern, with: replacement, options: .regularExpression)
    }

    private func pronounce(_ input: String) -> String {
        var text = input
        for match in technicalTerms.matches(in: input, range: NSRange(input.startIndex..., in: input)).reversed() {
            guard let range = Range(match.range, in: text), let spoken = pronunciations[String(text[range])] else { continue }
            text.replaceSubrange(range, with: spoken)
        }
        return text
    }

    private func pronounceNumbers(_ input: String) -> String {
        guard digitByDigit else { return input }
        var text = input
        let matches = Self.numbers.matches(in: input, range: NSRange(input.startIndex..., in: input))
        for match in matches.reversed() {
            guard let range = Range(match.range, in: text) else { continue }
            let number = text[range]
            guard number.count <= 100 else {
                text.replaceSubrange(range, with: "long token")
                continue
            }
            let groups = number.split(separator: ".")
            let spoken = groups.map { group in
                group.compactMap { digit in
                    digit.wholeNumberValue.map { Self.digitNames[$0] }
                }.joined(separator: ", ")
            }.joined(separator: groups.count > 2 ? " dot " : " point ")
            text.replaceSubrange(range, with: spoken)
        }
        return text
    }

    private func identifier(_ text: String) -> String {
        var spoken = replace(text, #"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])"#, " ")
        spoken = replace(spoken, #"(?<=[A-Za-z0-9])[_-](?=[A-Za-z0-9])"#, " ")
        return replace(spoken, #"(?<=[A-Za-z])\.(?=[A-Za-z])"#, " dot ")
    }

    private func inline(_ text: String) -> String {
        let source = replace(text, #"!\[([^\]]*)\]\([^)]*\)"#, "$1")
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: source, options: options) else {
            return pronounceNumbers(pronounce(source))
        }
        var spoken = ""
        for run in parsed.runs {
            let value = String(parsed[run.range].characters)
            spoken += (run.inlinePresentationIntent?.contains(.code) == true) ? identifier(value) : value
        }
        return pronounceNumbers(pronounce(spoken))
    }

    /// The line without block-quote markers, so a fence inside a quote is still a fence.
    private static func unquoted(_ line: String) -> String {
        var rest = Substring(line)
        while rest.first == ">" {
            rest = rest.dropFirst()
            rest = rest.drop(while: { $0 == " " })
        }
        return String(rest)
    }

    /// A code fence line: a run of three or more backticks or tildes, then optional text.
    /// A closing fence must use the same character, be at least as long as the opener, and have
    /// nothing after it. A backtick opener's text may not contain a backtick.
    private static func fence(_ line: String) -> (marker: Character, length: Int, info: String)? {
        guard let marker = line.first, marker == "`" || marker == "~" else { return nil }
        let run = line.prefix(while: { $0 == marker })
        guard run.count >= 3 else { return nil }
        let info = line.dropFirst(run.count).trimmingCharacters(in: .whitespaces)
        if marker == "`" && info.contains("`") { return nil }
        return (marker, run.count, info)
    }

    func blocks(_ markdown: String) -> [SpeechBlock] {
        let lines = markdown.components(separatedBy: .newlines)
        var result: [SpeechBlock] = []
        var paragraph: [String] = []
        var headers: [String] = []
        var inCode: (marker: Character, length: Int, info: String)?
        var inList = false

        func emit(_ text: String, pause: Double) {
            let words = text.split(whereSeparator: \.isWhitespace).map(String.init)
            var chunk = ""
            for word in words {
                if chunk.count + word.count > 300 && !chunk.isEmpty {
                    result.append(SpeechBlock(text: chunk, pause: 0.08))
                    chunk = ""
                }
                // Bound phoneme input even when the source contains a long hash or encoded blob.
                let spoken = word.count > 100 ? "long token" : word
                chunk += chunk.isEmpty ? spoken : " " + spoken
            }
            if !chunk.isEmpty {
                result.append(SpeechBlock(text: chunk, pause: pause))
            }
        }

        func flush() {
            emit(inline(paragraph.joined(separator: " ")), pause: 0.34)
            paragraph.removeAll(keepingCapacity: true)
        }

        func cells(_ line: String) -> [String] {
            var line = line
            if line.hasPrefix("|") { line.removeFirst() }
            if line.hasSuffix("|") && !line.hasSuffix(#"\|"#) { line.removeLast() }
            return replace(line, #"(?<!\\)\|"#, "\u{1F}").components(separatedBy: "\u{1F}")
                .map { $0.replacingOccurrences(of: #"\|"#, with: "|").trimmingCharacters(in: .whitespaces) }
        }

        for (index, raw) in lines.enumerated() {
            let line = raw.trimmingCharacters(in: .whitespaces)
            let unquoted = Self.unquoted(line)
            if let open = inCode {
                if let close = Self.fence(unquoted), close.marker == open.marker,
                   close.length >= open.length, close.info.isEmpty {
                    inCode = nil
                }
                continue
            }
            if let open = Self.fence(unquoted) {
                flush()
                inCode = open
                emit("Code block.", pause: 0.28)
                continue
            }
            if line.isEmpty {
                flush()
                headers.removeAll()
                inList = false
                continue
            }
            if !headers.isEmpty && line.contains("|") {
                if cells(line).allSatisfy({ $0.range(of: #"^:?-{3,}:?$"#, options: .regularExpression) != nil }) {
                    continue
                }
                let fields = cells(line).enumerated().map { index, field in
                    let label = index < headers.count ? headers[index] : "Column \(index + 1)"
                    return "\(inline(label)): \(inline(field))."
                }
                emit(fields.joined(separator: " "), pause: 0.27)
                continue
            }
            headers.removeAll()
            if line.contains("|"), index + 1 < lines.count {
                let next = cells(lines[index + 1].trimmingCharacters(in: .whitespaces))
                if next.count == cells(line).count && next.allSatisfy({
                    $0.range(of: #"^:?-{3,}:?$"#, options: .regularExpression) != nil
                }) {
                    flush()
                    headers = cells(line)
                    emit("Table.", pause: 0.24)
                    continue
                }
            }
            if line.range(of: #"^#{1,6}\s+"#, options: .regularExpression) != nil {
                flush()
                let heading = replace(replace(line, #"^#{1,6}\s+"#, ""), #"\s+#+$"#, "")
                let text = inline(heading)
                emit(text + (text.last.map { ".!?".contains($0) } == true ? "" : "."), pause: 0.48)
            } else if line.range(of: #"^(?:[-*+]|\d+[.)])\s+"#, options: .regularExpression) != nil {
                flush()
                let item = replace(line, #"^(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s*)?"#, "")
                let prefix = raw.first?.isWhitespace == true ? "Subitem. " : ""
                emit(prefix + inline(item), pause: 0.20)
                inList = true
            } else if line.range(of: #"^(?:-{3,}|\*{3,}|_{3,})$"#, options: .regularExpression) != nil {
                flush()
                inList = false
            } else if inList && raw.first?.isWhitespace == true {
                emit(inline(line), pause: 0.18)
            } else {
                inList = false
                paragraph.append(replace(line, #"^>+\s*"#, ""))
            }
        }
        flush()
        return result
    }
}
