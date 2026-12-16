# The parity tools

Small Node programs (Node 22 or later, no dependencies) that the `Parity` workflow runs. What
the workflow does with them, and what a maintainer has to set up, is in
[docs/PARITY.md](../../docs/PARITY.md).

| File | Role |
|---|---|
| `watch.mjs` | the watcher: reads the sources, compares with the last seen state, writes feature records |
| `sources.json` | the sources, each with a note on what it is and why it is read (or not) |
| `state.json` | the baseline state: what had already been seen when the watcher was first set up |
| `inbox/` | where a local run writes records (`<id>.json`). The workflow keeps its records on the `parity-state` branch instead |
| `issues.mjs` | opens one issue per record through `gh`, once |
| `implement-prompt.md`, `prompt.mjs` | the instructions for the coding agent, and the program that adds the records to them |
| `guard.mjs` | judges an agent's change and writes the pull request text |
| `ledger/` | one file per record that was handled, written by the agent: what was done about it |
| `lib/` | parsing, text handling, robots.txt, the HTTP client, record building, text cleaning |
| `test/` | `node:test` suites and the fixture pages they read |

## The watcher

```text
node tools/parity/watch.mjs --dry-run          # look, write nothing
node tools/parity/watch.mjs                    # write state.json and inbox/<id>.json
```

| Option | Meaning |
|---|---|
| `--dry-run` | fetch and report, write no file at all |
| `--baseline` | record everything that is there now as already seen, and write no records |
| `--only id,id` | read only these sources |
| `--state file`, `--inbox dir`, `--sources file` | use other paths than the ones beside the script |
| `--report file.json`, `--summary file.md` | also write the run report as JSON, and append the summary as Markdown |
| `--max-records n` | deliver at most n records in this run (default 12); the rest stay unseen and come next time |
| `--now iso-time` | the time to stamp records with, for reproducible runs |
| `--json` | print the report and the records as JSON instead of the summary |

It exits 0 when sources fail (they are listed in the report and tried again next run) and 2 only
when it cannot work at all: an unreadable sources file, a bad option.

### What it does, in order

1. For each enabled source: one request. Before the first request to a host it reads that host's
   `robots.txt` once and obeys it (longest matching rule, `Allow` wins a tie, `Crawl-delay`
   honoured); a path that is disallowed is not fetched, and a `robots.txt` that answers with a
   server error means the host is left alone for this run. Requests to one host are at least a
   second apart. The User-Agent is the plain generic one in `sources.json`. Stored `ETag` and
   `Last-Modified` values are sent back, so an unchanged page costs the server almost nothing.
2. The page is cut into entries by kind:
   - `feed`: RSS 2.0, Atom or a Sparkle appcast, one entry per item;
   - `markdown`: one entry per heading;
   - `html`: the article element only, one entry per heading, with per-request noise such as
     "Updated: 3 hours ago" removed;
   - `sitemap`: one entry per address.
3. Each entry is reduced to a fingerprint: a hash of its normalised text, plus short hashes of
   its sentences. Only fingerprints are stored. No upstream text is kept in this repository or
   on the state branch.
4. An entry whose fingerprint is not in the state is new or changed. If it mentions a keyword
   (`skydive`), or belongs to a source marked `"match": "all"`, it becomes a record. For a
   changed entry the sentence hashes tell which sentences are new, so the record quotes from
   those.
5. Sources with `"role": "hint"` (the system-card sitemap, the app's build feed) never make
   records. They are listed in the report as a sign that something may be about to change.

Same pages, same state and same `--now` give byte-identical records and state. An unchanged
world leaves `state.json` byte-identical.

### A feature record

```json
{
  "schema": 1,
  "id": "changelog-rss--app-2026-12-16-skydive-review--0123456789",
  "title": "Skydive learns to pause before sending",
  "date": "2026-12-16",
  "detected_at": "2026-12-16T10:17:00Z",
  "change": "new",
  "source": "changelog-rss",
  "source_name": "the ChatGPT and Codex changelog feed",
  "source_url": "https://example.com/changelog#skydive-review",
  "summary": "A few sentences in the watcher's own words: which source, what kind of change, which topics it touches.",
  "excerpt": "Under 300 characters quoted from the entry, around the first mention.",
  "topics": ["stopping or steering a running task", "safety checks or confirmations"],
  "content_hash": "3c9fae0805f497d1"
}
```

The id is stable: `<source id>--<readable slug>--<10 hex digits>`, where the digits hash the
source, the entry's key and its content. The same entry with the same content always gets the
same id, which is how an issue is never opened twice; an entry whose content changed gets a new
id and `"change": "updated"`. `title` and `excerpt` are quoted from the source and must be
treated as untrusted text wherever they are shown; `summary` is assembled from a fixed
vocabulary and contains no upstream wording.

### The sources

`sources.json` is the list, and every entry carries a `note`. Enabled on 2026-12-15: the
changelog feed, the Skydive documentation page, the Skydive help article, three release-notes
help pages, the "what's new" page, two news feeds, the API changelog, the forum's `skydive` tag
(announcements only), and the two hint sources. Disabled, each with its reason in the file: the
forum's announcements category feed and the video feed (their `robots.txt` disallows them), the
status feed (outages, not features), the developers feed (a resources feed without changelog
entries) and X (no feed, and not scraped).

To add a source: add an entry with a new `id`, an `https` address, a `kind`, and a `note`; save
a fixture page that has the same structure but your own wording under `test/fixtures/`; add a
parsing test; then run `node tools/parity/watch.mjs --baseline --only <id> --state <state file>`
against the state the workflow uses, so that what is already on the page does not arrive as
twenty new records. For the workflow that state is `state.json` on the `parity-state` branch;
`state.json` here is only what a brand-new state branch starts from.

### When a source's page changes shape

The entry keys or the text of every entry change at once, so everything looks new and the run
hits `--max-records` again and again. Fix the parser and its fixture, then re-baseline that one
source with `--baseline --only <id>`.

## The other programs

```text
node tools/parity/issues.mjs --records-dir <dir> --out issues.json [--agent-configured true|false] [--broken-report report.json]
node tools/parity/prompt.mjs --records-dir <dir> --issues issues.json --out prompt.md
node tools/parity/guard.mjs --records-dir <dir> --issues issues.json --out-dir <dir> [--run-url <url>] [--auto-merge true|false]
```

`issues.mjs` needs `gh` signed in and a repository to act on. `guard.mjs` is run inside a git
checkout in which the change to judge is staged; it writes `verdict.json`, `pr-title.txt`,
`pr-body.md` and `commit-message.txt`, and exits 1 when the change is rejected. Every piece of
upstream text that these programs put into an issue, a pull request or the prompt goes through
`lib/safe.mjs` first: no markup, no mentions, no code fences, no control characters, and links
only when they are plain `https` addresses.

### The ledger

For every record the agent writes `ledger/<record id>.json`:

```json
{
  "id": "<record id>",
  "status": "implemented",
  "notes": "One to three sentences: what was done, or why not.",
  "tests": ["names of the tests that prove it"]
}
```

`status` is one of `implemented`, `already-covered`, `not-applicable` and `blocked`. `blocked`
means the change needs something OpenDive cannot honestly do (a model ability only one vendor
has, a loosened safety rule) and is waiting for a person. The ledger is the record of what
OpenDive did about each upstream change, and the first place the agent looks to see whether a
change is already covered.

## Tests

```text
node --test "tools/parity/test/*.test.mjs" "tools/release/test/*.test.mjs"
```

The fixture pages under `test/fixtures/` are written for the tests. They have the structure of
the real pages and none of their text. The watcher tests use an injected `fetch` and clock, so
they are deterministic and touch no network; one test starts a server on the loopback address
to exercise the command line end to end. The suite takes about ten seconds because the
politeness delays are real.
