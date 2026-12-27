# Packs

A pack teaches the engine about one kind of paperwork in one place: which documents exist, what is on
them, how years work, and what a complete year contains.

**Without a pack**, the engine reads any document, names it and answers questions about it. **With one**,
it knows that a page is a Form 16, which tax year it belongs to, and that November's statement is missing.

**Packs are data, not code.** They are YAML and Markdown. A new kind of behaviour is a new engine feature
first, which packs can then use.

| Layer | What it is | Here |
|---|---|---|
| Domain | Words every country shares: categories, groups, fields | `finance` |
| Implementation | One domain in one country | `finance-india`, `finance-usa`, `finance-canada` |
| Add-on | Adds to an implementation, and never removes | none here |

Check your work with:

```bash
cargo run -p pramanam-cli -- packs check packs
```

## Add a document type

1. Copy the closest file in `packs/<pack>/types/` and give it a new `id`.
2. Describe it under `recognise`, and list its `fields` with the labels printed on the form.
3. Add a made-up page to `samples/<country>/specimens.txt` and draw it with `samples/specimens.sh`.
4. Run `packs check`, then `cargo test`.

To add a bank, add one line to the country's `institutions.yaml`. Leave out names used in several countries.

A note on the law needs a link to the official text. It says what a rule is, never what to do.

---

## 1. Layout

Every pack, at every layer, has the same layout. Every file except `pack.yaml` is optional.

```
<pack>/
  pack.yaml          identity, layer, what it extends
  periods.yaml       how documents are bucketed in time
  categories.yaml    sections within a period
  groups.yaml        kinds of things documents belong to (an account, a person…)
  fields.yaml        shared field definitions
  types/*.yaml       document types
  institutions.yaml  names of the country's common banks and brokers (a plain list): one heading a
                     page says the country. Not names used in several countries; longest name wins
  expectations.yaml  what a period should contain
  figures.yaml       values computed in code
  export.yaml        how a period is exported
  reference.yaml     cited reference values (thresholds, limits)
  law/*.md           short notes on the law, each citing the official text (see §11)
```

## 2. `pack.yaml`

```yaml
id: finance-india
kind: implementation        # domain | implementation | add-on
extends: finance            # domain packs extend nothing
name: Finance · India
version: 2027.1.0           # recorded on every fact the pack reads
format: 1                   # pack-format version the engine must support
summary: Payslips, Form 16, bank statements, 26AS and more, filed by financial year.
signer: ByteBanyan
```

**Inheritance.** A pack adds to what it extends. It may *fill in* things its parent left open,
such as giving a domain's abstract type real fields or a name pattern. It may *relabel* things
for its locale. It may not remove anything or change an id.

## 3. `periods.yaml` — time buckets

How documents are grouped in time. This is a setting, not hard-coded rules for any country.

```yaml
kind: yearly               # yearly | none
starts: 04-01              # month-day; 01-01 = calendar year
names:                     # labels by when the period starts
  - until: 2026-03-31
    label: "FY {start}-{end:yy}"
  - from: 2026-04-01
    label: "Tax year {start}-{end:yy}"
printed:                   # how documents name a year in words (types with year_by_name)
  - words: [financial year, fy, tax year]
  - words: [assessment year, ay]
    offset: -1             # an assessment year names the year after the one it assesses
```

A year named in words counts only as the words followed by two years that follow each other
(`2024-25`, `2024-2025`); code turns it into the year's first and last day. Where years are calendar
years (`starts: 01-01`) it is one year right after or right before the words ("Tax year 2024",
"2024 Form 1099-B"), never one that is part of a date or a form's revision ("Rev. January 2024").

Each type says which of its dates places it in a period (§6). A domain may leave periods
undefined, in which case each implementation sets them. Medical, for example, may use calendar
years or none.

## 4. `categories.yaml` — sections within a period

```yaml
- id: <id>
  label: <shown name>
  about: <one line; also tells the model what belongs here>
```

"Other" always exists. A document no type matches is placed in a category by the model, using
each category's `about` text; failing that, it goes to Other.

## 5. `groups.yaml` — what documents belong to

A generalization of accounts: a thing that many documents over time are about.

```yaml
- id: <id>                   # e.g. account (finance), person (medical)
  label: <shown name>        # "Accounts", "People"
  key: [<field>, …]          # how one is told from another
  title: "<template>"        # how one is shown
```

Types join a group (§6). Inside a period, each category lists its
groups (e.g. Banking → "Aranya Bank ••4321"), each with its documents in date order and any
expectation gaps marked in place.

## 6. `types/*.yaml` — document types

```yaml
id: <id>
label: <shown name>
abstract: false               # true: only a shape for child packs to fill in
category: <category id>
any_country: false            # true: every country has this type; the page says which one
group: <group id>             # optional
recognise:                    # hints for the model, not rules
  about: <one line>
  words: [<word>, …]
  titles: [<title>, …]        # only unmistakable ones: the name the document prints as its title.
                              # Heading the page, it settles the type without asking the model
period_from: period.end       # period.end | period.start | issued | none (not about any year)
year_by_name: false           # true: covers one whole year and may only name it (§3 printed)
fields: [<field id or inline field>, …]
table: <table id>             # optional, e.g. a transactions table
name: "<template>"
notes: <told to the model when it reads this type>
read:                         # optional: how the model reads this type
  shared: [people, references, fields, tables]   # shared lists to ask for (absent: all)
  page_kinds:                 # optional: the model says what each page is
    - {id: <id>, about: <one line>}
  values_from: [<page kind>, …]  # optional: labelled values only from these pages
  lists:                      # the type's own lists of rows
    - id: <id>
      title: <kept as a table with this title>
      about: <what goes in it>
      max: <rows a page may give, 1-500>
      columns:
        - {id: <id>, label: <shown>, about: <optional>, choices: [<value>, …]}
```

- **Country.** A type belongs to its pack's country (a W-2 is American) unless it says
  `any_country: true` (a bank statement). A type id that packs of two countries share must say so in
  both, with the same label. Such a document is read, filed and expected by the pack of the country
  it is from; with that pack off, by the first pack that knows the type.
- **Reading.** Reading starts with one short call on the first page: which country is this from,
  and which of the known types is it? Every page is then read with that country's pack: the type's
  prompt and schema (its fields, its table, its
  `read:` lists and page kinds, and only the shared lists it asks for). Every list has a ceiling,
  so a model that starts repeating an entry stops. Each own list is kept as a table titled
  `title`, so whatever reads tables finds it.

- **Field kinds** are a fixed set: `money`, `date`, `text`, `number`, `id`, `percent`.
- **A light type** has only an id, label, category, `recognise` and `name`. It files a kind of
  document correctly without describing its fields.
- **Templates** can only fill in placeholders (`{issuer}`, `{period:MMM yyyy}`, `{field:x}`…).

### `view:` — how a document is drawn

A document opens on a picture of what it says. The type says which picture and which of its fields
play which part; a program showing it draws it and knows no pack's field names. Optional: a type without one gets
the general page. Checked when the pack loads (unknown kind, field, list or column = error).

```yaml
view: {kind: payslip, headline: net_pay, whole: gross_pay, parts: [tax_deducted, provident_fund], rest: net_pay}
view: {kind: tax-return, headline: total_tax, steps: [adjusted_gross_income, taxable_income, total_tax]}
view: {kind: brokerage, headline: account_value, rows: {list: trades, label: security, amount: amount, date: date, side: side}}
```

| Key | Meaning |
|---|---|
| `kind` | `passport` (whose, how long, stamps on a timeline, visas), `transfer` (from whom, how much, to whom), `validity` (a bar from its first day to its last, today marked), `statement` (balance line, money in and out, rows), `payslip` and `form` (one bar: a whole and its parts), `tax-return` (values side by side), `brokerage` (each row a bar), `general` |
| `headline` | The one value shown largest |
| `whole`, `parts`, `rest` | The bar: the total, what came out of it, and what was left when the document prints it. A part not found is left out. Parts must come out of that same whole |
| `steps` | Values compared on one scale |
| `rows` | A `read:` list, and which of its columns are the label, amount, date, side, gain, until and country. For a passport: its stamps |
| `spans` | The same, for rows that each last from `date` to `until` (visas) |
| `from`, `to` | Fields: who sent and who received (`transfer`), or the first and last day. `validity` uses the document's own period (or issue date) for one not named |
| `from_people`, `to_people` | Or the roles people have on the document (`remitter`, `beneficiary`) |
| `country` | The field that says which country the document is from, or `issuer`: for a type that comes from other countries than its pack's (a visa). Not printed = "Country not found", never the pack's country |

Only printed values are drawn, or what code works out from them, marked as such.

## 7. `expectations.yaml` — what a period should contain

```yaml
- id: <id>
  title: <shown>
  operator: <operator>
  type: <type id>
  per: period | issuer | <group id>
  when: <type id>             # optional: only when this type is present
  every: month                # for `each-interval`
```

The operators are a fixed engine set:

| Operator | Meaning |
|---|---|
| `coverage` | Days of the period that no document's own date range covers. Works for any cadence. |
| `one-per-period` | At least one document of the type in each period. |
| `each-interval` | One document per month, quarter, etc., between the first and last seen. |

## 8. `figures.yaml` — values computed in code

```yaml
- id: <id>
  title: <shown>
  operator: sum-field | sum-rows
  types: [<type id>, …]
  field: <field id>                # sum-field
  rows: {side: credit, match: […]} # sum-rows
  by: [period, issuer | <group> | type]
  where: {field: <field id>, is: [<value>, …]}   # optional: only documents whose field reads so
```

Each figure lists every value it used, and the model may quote it in Ask.

## 9. `export.yaml` — exporting a period

```yaml
folder: "{period} — {vault}"
path: "{category.n} {category}/{document}"
index: true          # index.csv
figures: true        # figures.csv with the values used
```

The export copies files into one folder. Originals are never touched.

## 10. `reference.yaml` — cited values

Values with a citation and the dates they apply from. Nothing uses them yet. They stay in the
format so figures and answers can quote them later.

---

## 11. `law/*.md` — notes on the law

A short, factual gist of one provision. It is not a copy of the law. Each note has front matter:

```markdown
---
id: deduction-80tta
title: Deduction for savings account interest (s.80TTA)
citation: Income-tax Act 1961, s.80TTA
url: https://…            # the official text
words: [80tta, savings interest, deduction]   # when Ask should consult it
reviewed: 2026-12-19
status: draft — verify before release
---
Under the old regime, an individual … up to ₹10,000 a year …
```

- Types, expectations, figures, periods and reference values cite notes by id (`law: [...]`). The
  loader refuses a reference to a note that does not exist.
- Ask consults at most two notes whose `words` match the question, and cites each one as a
  "Pack note" with its link. The prompt allows quoting a note only to state what a rule says,
  never as advice.
- Pramanam never fetches `url`. The user opens it in their browser. So law notes add no
  network call.

## 12. What the engine understands (format 1)

| Thing | Values |
|---|---|
| Pack kinds | `domain`, `implementation`, `add-on` |
| Field kinds | `money`, `text`, `date` |
| A type's `period_from` | `period.end`, `period.start`, `issued`: which date files the document into a year; `none`: never filed under a year (a passport) |
| A type's `year_by_name` | with no dates read, the first year the page names in `periods.printed` words is its period |
| Expectation operators | `coverage` (the period's days covered, per group), `one-per-period` (`per: period \| issuer \| account`), `each-interval` (`every: month`) |
| Figure operators | `sum-field` (a field over `types`), `sum-rows` (table rows on a `side`, matching words); either may take `where` (a field's value, any case) |

**Merging.** The domain is read first, then the implementation, then each add-on. An add-on can
add types, fields, expectations, figures, reference values and notes, and add fields or notes to
a type it extends. It can never remove anything. Abstract domain types are dropped unless an
implementation fills them in. Category `other` is always last.
