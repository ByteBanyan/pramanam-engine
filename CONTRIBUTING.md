# Contributing

Thank you for helping. Small, focused changes are easiest to accept.

## Never send a real document

Not in a pull request, an issue or a screenshot, and not with the names blacked out. Amounts, dates and an
employer's name can point to one person, and a public repository can't be taken back. Describe the layout, or
draw a made-up page like the ones in `samples/`.

## Good first changes

- **A bank or broker we don't know:** one line in the country's `institutions.yaml`.
- **A new or changed form:** a file in `packs/<pack>/types/`, a made-up sample, and a link to the official
  form. Steps are in [docs/packs.md](docs/packs.md).
- **A mistake in a note on the law:** the fix, with a link to the official text.

## Before you open a pull request

```bash
./runtime/fetch-pdfium.sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For a larger change, open an issue first so we can agree on it.

Contributions are accepted under the Apache-2.0 licence, as its section 5 describes. Changes merged here
may or may not appear in ByteBanyan's own products.

## Security

Found something that could expose someone's documents? Open an issue that says only that you found one,
without the details, and we will arrange a private way to talk.
