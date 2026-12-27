# runtime

Nothing here is compiled into the engine. Each script puts a pinned, checksum-verified or locally
built program into `bin/` (gitignored), where the engine finds it.

| Script | What it does |
|---|---|
| `fetch-pdfium.sh` | PDFium, which reads PDFs. Its version must match the `pdfium-render` feature in `engine/Cargo.toml` |
| `fetch-llama.sh` | llama.cpp's `llama-server`, which runs the models |
| `build-vision.sh` | A small helper for macOS Vision, which reads scans |
| `build-apple.sh` | A small helper for Apple's on-device model. Needs Xcode 26; runs on macOS 26 or later |

macOS on Apple Silicon only, for now. To add a platform, add its asset and SHA-256 to the two fetch
scripts, and its library names to `engine/src/pdf.rs` and `engine/src/llama.rs`.

`llama-server` listens on 127.0.0.1 only, on a random port with a key made for that session. It starts
when it is needed and stops when idle or when the program ends.
