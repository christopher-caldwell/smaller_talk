# Third-party notices

- **gpui-updater-core** 0.4.4, Apache License 2.0, https://github.com/AprilNEA/gpui-updater.
- **minisign-verify** 0.2.5, MIT, https://github.com/jedisct1/rust-minisign-verify.
- **sherpa-onnx** v2.0.4 (static libraries and `c-api.h`), Apache License 2.0,
  https://github.com/k2-fsa/sherpa-onnx. The static build includes ONNX Runtime (MIT)
  and utf8proc (see LICENSE-utf8proc.md).
- **loqui-g2p** 0.4.0, https://github.com/Awakened-Labs/loqui, MIT. This build uses the
  English pronunciation crate only. It includes the Apache-2.0 Misaki 0.9.4 lexicons and
  ported English rules (https://github.com/hexgrad/misaki), spaCy 3.8.16 tokenizer
  data (MIT), and Peter Reid’s Apache-2.0 English pronunciation models for
  [US](https://huggingface.co/PeterReid/graphemes_to_phonemes_en_us) and
  [UK](https://huggingface.co/PeterReid/graphemes_to_phonemes_en_gb) English.
- **fancy-regex** 0.14.0, https://github.com/fancy-regex/fancy-regex, MIT.
- **Kokoro 82M** (`kokoro-multi-lang-v1_0`), Apache License 2.0, https://huggingface.co/hexgrad/Kokoro-82M.
  Downloaded by the owner's explicit action; its `LICENSE` is kept beside the model files.
- `crates/speech-helper/swift/Markdown.swift` and the playback and Kokoro code in `crates/speech-helper/swift/Engine.swift` are adapted
  from Private Reader (https://github.com/christopher-caldwell/local_reader), by the same owner.

The Apache License 2.0 text is included in LICENSE-GPUI-APACHE.

## MIT License

- minisign-verify — Copyright (c) 2019-2025 Frank Denis
- loqui-g2p — Copyright (c) 2026 Awakened Labs Inc.
- spaCy — Copyright (c) 2016-2026 ExplosionAI GmbH, 2016 spaCy GmbH, 2015 Matthew Honnibal.
- fancy-regex — Copyright 2015 The Fancy Regex Authors.
- ONNX Runtime — Copyright (c) Microsoft Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
