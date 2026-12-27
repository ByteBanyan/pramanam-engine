# samples

Made-up documents only. Every person, bank, employer and number here is invented.

**Never add a real document, not even a redacted one.** Amounts, dates and an employer's name are often
enough to point to one person, and a public repository can't be taken back.

| Folder | What is in it |
|---|---|
| `pdf/` | Statements and forms for the tests, two of them locked. Drawn by `pdf/make.sh` |
| `us/`, `ca/` | One page per document type of the USA and Canada packs, named by type. The text is in `specimens.txt`; `specimens.sh <folder>` draws the PDFs |
| `eval/` | Harder statements, each with the right answers in a `.truth.json`, for `scorecard` |

The scripts need Ghostscript (`brew install ghostscript`).
