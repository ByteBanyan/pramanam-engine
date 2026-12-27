# Pramanam Engine

[![CI](https://github.com/ByteBanyan/pramanam-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/ByteBanyan/pramanam-engine/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)
![Platforms: macOS, Windows, Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey.svg)
[![Runs on llama.cpp](https://img.shields.io/badge/runs%20on-llama.cpp-black.svg)](https://github.com/ggml-org/llama.cpp)
[![Models from Hugging Face](https://img.shields.io/badge/models-Hugging%20Face-ffcc4d.svg)](https://huggingface.co/Qwen/Qwen3-VL-4B-Instruct-GGUF)
[![ByteBanyan Labs](https://img.shields.io/badge/ByteBanyan-Labs-2e7d32.svg)](https://bytebanyan.com/research/)

*Your documents, understood. Your taxes, evidenced.*

Pramanam (प्रमाणम्) is Sanskrit for "proof; a valid means of knowing". This engine reads a pile of
statements, payslips and tax forms on your own computer. It names each one, records what it says and which
page says it, works out what is missing for the year, and answers questions with the documents behind
every answer.

It is a Rust library and a command-line tool for macOS, Windows and Linux. Early days: version 0.1.

## What it does

| Step | What happens |
|---|---|
| Add | PDFs, images and ZIPs are copied into a vault, a folder you choose. Originals are never changed |
| Unlock | A password you save for a bank is tried only on that bank's files |
| Read | The PDF's own text, or macOS Vision for scans on a Mac. A model on your computer then finds the values |
| Name | `Aranya Co-operative Bank · Savings ••4321 · Apr 2024` instead of `stmt_0423.pdf` |
| Check | What a complete tax year should hold, and what you don't have |
| Ask | Answers come only from your documents, and cite them |

## Try it

You need [Rust](https://rustup.rs) 1.88 or later, about 3.6 GB for the two models, and:

| System | Also install |
|---|---|
| **macOS**, Apple silicon | Xcode's command line tools: `xcode-select --install` |
| **Windows** 10 or 11, x64 | The C++ build tools that Rust's installer offers, and [Git for Windows](https://git-scm.com/download/win). Run every command here in **Git Bash**, which comes with it |
| **Linux**, x64 | On Ubuntu or Debian: `sudo apt install build-essential pkg-config libdbus-1-dev curl git`. Built and tested on Ubuntu 24.04 |

```bash
git clone https://github.com/ByteBanyan/pramanam-engine.git
cd pramanam-engine

./runtime/fetch-pdfium.sh       # reads PDFs
./runtime/fetch-llama.sh        # runs the models
cargo install --path cli --locked

pramanam engines --fetch        # downloads the models: 2.95 GB to read, 0.64 GB to search
```

On a Mac, also run `./runtime/build-vision.sh`, which reads scans with macOS Vision.

Keep the cloned folder: the tool finds its packs and runtime there. Then use the made-up samples:

```bash
export PRAMANAM_VAULT=~/pramanam-try

pramanam add samples/pdf/statement-open.pdf samples/pdf/form16-specimen.pdf samples/us/w-2.pdf
pramanam read
pramanam docs
pramanam missing
pramanam ask "How much tax did my employer deduct?"
```

`missing` prints lines like these:

```
FY 2024-25  Form 26AS: One per financial year with any documents.
TY 2024  Filed Form 1040: The federal individual income tax return for the year, if filed.
```

| Command | What it does |
|---|---|
| `add` · `ls` · `unlock` | Put files in, list them, open a locked one |
| `read` · `docs` · `show` | Read what is new, list documents by name, show one document's values |
| `missing` · `totals` | What the year still needs, and sums added up in code |
| `index` · `ask` | Build the search index, ask a question |
| `packs` · `engines` · `passwords` | What is installed or saved |
| `contribute` · `check-twin` | Make a layout to share, check one someone offers |

### What differs by system

| | macOS | Windows and Linux |
|---|---|---|
| Models run on | The graphics chip (Metal) | The processor. With a graphics card, try `./runtime/fetch-llama.sh --vulkan` |
| Scans | macOS Vision gets the text, then the model reads it | The model reads the picture of the page. Its values are found, but not every word is searchable |
| Saved passwords | Keychain | Windows Credential Manager, or the Secret Service on Linux (GNOME Keyring, KWallet). Without one, everything else still works |

Every change is built and tested on all three. Those tests don't run the models, which so far have been used
only on Macs. If you try them on Windows or Linux, please
[tell us](https://github.com/ByteBanyan/pramanam-engine/issues) how fast it was and what broke.

The models matter: without them the tool can recognise many typed forms and their year, but it reads
almost none of the values, and `ask` does not work.

## What it runs on

[llama.cpp](https://github.com/ggml-org/llama.cpp) runs the models, and
[Hugging Face](https://huggingface.co) is where they come from. No Python, and no Hugging Face account or
token. Nothing below is included in this repository; you download it once.

| Part | Job | Pinned to | Size | Licence | Fetched by |
|---|---|---|---|---|---|
| [llama.cpp](https://github.com/ggml-org/llama.cpp/releases/tag/b13468) | Runs the models | `b13468` | | MIT | `runtime/fetch-llama.sh` |
| [Qwen3-VL 4B Instruct](https://huggingface.co/Qwen/Qwen3-VL-4B-Instruct-GGUF) | Reads documents, answers questions | `1cd86afb` | 2.95 GB | Apache-2.0 | `pramanam engines --fetch` |
| [Qwen3-Embedding 0.6B](https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF) | Finds passages by meaning | `370f27d7` | 0.64 GB | Apache-2.0 | `pramanam engines --fetch` |
| [PDFium](https://github.com/bblanchon/pdfium-binaries/releases/tag/chromium%2F8179) | Reads PDFs | `chromium/8179` | | [PDFium's own](https://pdfium.googlesource.com/pdfium/+/refs/heads/main/LICENSE) | `runtime/fetch-pdfium.sh` |

- Every download is checked against a SHA-256 written in this repository.
- Models go into the usual Hugging Face cache (`~/.cache/huggingface/hub`, or where `HF_HOME` points), so a
  copy another program already downloaded is used, not fetched again.
- To keep everything in a folder of your own, set `PRAMANAM_MODELS`.

## Where your data goes

Nowhere. There is no account, no analytics and no server of ours. The tool uses the network only when
you run the setup scripts (GitHub) or `engines --fetch` (Hugging Face), and sends nothing about you or your
documents. The model server listens on your own computer only, with a
key made for each session. Passwords stay in your system's own password store.

## How it stays honest

- **Nothing is invented.** A value that is not on the page is "not evidenced", never a guess.
- **Every value has its proof**: file, page, model, and the pack that read it.
- **Models read; code counts.** Totals, dates and tax years are worked out in plain code.
- **It organizes; it does not advise.** This is not tax advice.

Models still misread. Check a value against its page before you rely on it.

## Packs

What a Form 16 or a W-2 is lives in [packs](docs/packs.md): plain YAML, no code.

| Pack | Tax year | Document types |
|---|---|---|
| Finance · India | April to March | 18 |
| Finance · USA | Calendar year | 19 |
| Finance · Canada | Calendar year | 13 |

Packs carry short notes on the law, each linked to its official source. The notes for India are still
marked as drafts.

## Layout

```
engine/    the library: vault, reading, naming, search, Ask, packs
cli/       the `pramanam` command
packs/     what each country's documents are
runtime/   scripts for PDFium and llama.cpp, and the macOS helpers
samples/   made-up documents
docs/      how packs work
```

## Share a layout

Banks and employers print things in thousands of ways. You can help the engine read yours, without sharing
your document:

```bash
pramanam contribute statement.pdf
```

It makes a *twin*: the same layout with made-up names, numbers and dates. You check it beside your document,
and only then choose to upload it to
[Pramanam Layouts](https://huggingface.co/datasets/bytebanyan/pramanam-layouts), an open dataset on Hugging
Face. The tool itself sends nothing.

## Contributing

A bank we don't know or a form that changed this year is the most useful thing you can add. See
[CONTRIBUTING.md](CONTRIBUTING.md). **Please never send a real document**, not even a redacted one.

## Pramanam, the app

This engine was built for [Pramanam](https://pramanam.bytebanyan.com), ByteBanyan's Mac app. Its core
intelligence is contributed here as open source.

## Citation

```bibtex
@misc{pramanamengine,
  title        = {pramanam-engine: local-first reading of personal financial documents, with evidence},
  author       = {Kumarskandpriya, Viswanath},
  organization = {ByteBanyan Labs},
  year         = {2026},
  url          = {https://github.com/ByteBanyan/pramanam-engine}
}
```

## License

Apache-2.0. See [LICENSE](LICENSE).

Built by [ByteBanyan Labs](https://bytebanyan.com/research/).
