# Skydive parity: how OpenDive keeps up by itself

OpenDive follows what Skydive does. When a public source says Skydive changed, the `Parity`
workflow (`.github/workflows/parity.yml`) notices within about two hours, opens an issue, asks a
coding agent to bring the same behaviour to OpenDive, checks the result on Linux, macOS and
Windows, opens a pull request and, if you leave it switched on, merges and releases it.

Nothing here works until the one-time setup below is done. Until then the workflow still
watches and still opens issues; it just stops there and says so in each issue.

## One-time setup

All of this is in the repository's **Settings**.

| # | Where | What to set | Needed for |
|---|---|---|---|
| 1 | Actions > General > Workflow permissions | Tick **Allow GitHub Actions to create and approve pull requests** | opening the pull request |
| 2 | Secrets and variables > Actions > Variables | `PARITY_AGENT_CMD`: the shell command that runs your coding agent (see below) | the implementation step |
| 3 | Secrets and variables > Actions > Secrets | `PARITY_AGENT_API_KEY`: the agent's API key | the implementation step |
| 4 | Secrets and variables > Actions > Variables | `PARITY_AGENT_KEY_ENV` (optional): the environment variable name your agent reads its key from, for example `OPENAI_API_KEY` | agents that want the key under their own name |
| 5 | General > Pull Requests | Tick **Allow auto-merge** and **Allow squash merging** | merging without a person |
| 6 | Branches (or Rules > Rulesets) for `main` | Require status checks to pass, and add the check named **`gate`** | merging only after the checks pass |
| 7 | Secrets and variables > Actions > Variables | `PARITY_AUTO_MERGE` (optional): `true` or `false`. Unset means `true` | the one switch for merging without a person |
| 8 | Secrets and variables > Actions > Secrets | `PARITY_PUSH_TOKEN` (optional, see "Which token pushes") | faster releases, CI started by the pull request itself |

Notes on the rows:

- **Row 6 matters most.** `gate` is the last job of `CI`; it succeeds only when formatting,
  clippy, the tests on Linux, macOS (two versions) and Windows (x64 and arm64), both Windows
  type-checks and the tool tests all succeeded. It does not wait for the live Windows desktop
  test (`live-windows`), which shows as a check of its own. The `gate` check appears in the list
  after CI has run once on a pull request. If `main` has no required check, "merge when ready"
  would mean "merge at once", so the workflow refuses to switch auto-merge on and says so on the
  pull request.
- **Do not protect the `parity-state` branch.** The workflow creates it on its first run and
  keeps the watcher's memory there (hashes of what it has seen, and every record it delivered),
  so that `main` never has to accept a push from the workflow for that.
- The labels (`skydive-parity`, `parity-release`, `parity-needs-review`, `parity-blocked`,
  `parity-watcher`) are created by the workflow.
- Scheduled workflows are switched off by GitHub after 60 days without any activity in a public
  repository. GitHub sends an e-mail first; press **Enable workflow** on the Actions page.

### The agent command

`PARITY_AGENT_CMD` is run with `bash -c` in the repository root on an Ubuntu runner that has
Node 22, the pinned Rust toolchain with rustfmt and clippy, and both Windows targets installed.
It is given:

| Environment variable | Value |
|---|---|
| `PARITY_PROMPT_FILE` | path of the prompt: the rules, the steps and the records (built from `tools/parity/implement-prompt.md`) |
| `PARITY_AGENT_API_KEY` | the secret |
| the name in `PARITY_AGENT_KEY_ENV`, if set | the same secret under the name your agent expects |

The command must install the agent if the runner does not have it, read the prompt from the
file, work without asking questions, leave its changes in the working tree (committed or not)
and exit with 0. It has 75 minutes. Two shapes that such a command usually takes, to be checked
against your agent's own documentation before use:

```text
npm install --global <agent-package> && <agent> --non-interactive --prompt-file "$PARITY_PROMPT_FILE"
npm install --global <agent-package> && <agent> run "$(cat "$PARITY_PROMPT_FILE")"
```

Use an API key that can do nothing but call the model, with a spending limit. The agent's job
can read the repository and holds that one key; it holds no other secret and no token that can
write.

### Which token pushes

GitHub does not start workflows for things a workflow does with its own token. That gives two
ways to run this, and both work:

| | Without `PARITY_PUSH_TOKEN` (default) | With `PARITY_PUSH_TOKEN` |
|---|---|---|
| Pull request author | github-actions[bot] | the token's owner |
| CI on the pull request | started explicitly by the workflow on the branch (same checks, same commit) | starts by itself, like any pull request |
| Release after the merge | at the next scheduled run, so up to two hours later | minutes after the merge |
| CI on `main` after the merge | does not run for that merge commit | runs |

If you add the token, make it a fine-grained personal access token (or a GitHub App token) for
this repository only, with **Contents: read and write** and **Pull requests: read and write**
and nothing else. It is used by one job, which runs no code from the agent's change.

## What a run does

1. **ship.** Looks for merged pull requests labelled `parity-release` that the newest release
   tag does not contain. If there are any, it raises the patch version in `Cargo.toml` and
   `Cargo.lock` (`tools/release/version.mjs`), commits that as github-actions[bot], tags
   `vX.Y.Z`, pushes the tag and starts the `Release` workflow for it
   ([RELEASING.md](RELEASING.md)). The tag is what the release is built from. The workflow also
   tries to push the version commit to `main`; a protected `main` refuses that push, which is
   reported as a warning and changes nothing else: the next release counts on from the tag. In
   that case the version in `Cargo.toml` on `main` stays behind the released one until you bump
   it in a pull request.
2. **watch.** Runs `tools/parity/watch.mjs` ([tools/parity/README.md](../tools/parity/README.md)):
   one request per source, compared with the state on the `parity-state` branch. Each new or
   changed entry that mentions Skydive becomes a feature record, at most six per run (the rest
   wait for the next run). For each record it opens one issue labelled `skydive-parity`; a
   record that already has an issue, open or closed, does not get a second one. Then it commits
   the state. If no agent is configured, the issue says so and the run ends here.
3. **implement.** Builds the prompt and runs your agent. Whatever the agent changed is kept as a
   patch. For each record the agent must also write `tools/parity/ledger/<record id>.json` with
   one of four outcomes: `implemented`, `already-covered`, `not-applicable` or `blocked`.
4. **verify.** Runs the whole of `CI` on the patch: `cargo fmt --check`, `cargo clippy` with
   warnings as errors, the full test suite on Linux, macOS and Windows, and `cargo check` for
   `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`. A patch that fails never becomes a
   pull request; the issues get a comment with a link to the run.
5. **open_pr.** Judges the patch with `tools/parity/guard.mjs` (next section), commits it as
   github-actions[bot] on a branch `parity/run-...`, opens a pull request whose description
   links every issue ("Closes #n" for implemented records, "Refs #n" for blocked ones), and
   switches auto-merge (squash) on when that is allowed.
6. After the merge, the next **ship** tags and releases it. Installed copies pick the release up
   through `latest.json`.

To run it by hand: Actions > Parity > Run workflow, from `main`. Tick `dry_run` to only see what
the watcher would report. Put record ids (comma-separated) into `records` to hand records that
already have an issue to the agent again, for example after a failed attempt; the comment the
workflow leaves on a failed issue contains the ids.

## What the guard decides

The guard is the part that stands between an agent's patch and `main`. It reads the patch as
data and never runs it.

**Rejected outright (no pull request):**

- no change at all, no ledger file for a record, a ledger file that is malformed or names
  another record, or a ledger file for a record that is not part of this run;
- any change under `.github/` or `tools/` other than this run's ledger files, so the agent can
  never change the workflows, the watcher or the guard that judge it;
- symbolic links, submodules, paths that leave the repository;
- a record marked `implemented` with no change outside the ledger.

**Held for a person (pull request opened with the label `parity-needs-review`, never merged by
the workflow):**

- changes to the safety checks (`safety.rs`, anything under a `safety/` directory), the app's
  update code, build scripts, `Info.plist`, entitlements, `tauri.conf.json`, capability files,
  Windows manifests, the toolchain or cargo configuration, `LICENSE`, `.gitignore`, or these two
  documents;
- any new third-party package in `Cargo.lock`, and any binary file;
- more tests removed than added, or more than 1,500 added lines;
- added lines that repeat a run of words from the upstream excerpt (copying);
- product changes although no record is marked `implemented`, or a rewrite of a ledger file
  that already exists.

Everything else is clean. A clean patch is set to merge by itself when `PARITY_AUTO_MERGE` is
not `false` and `main` has a required check. Set `PARITY_AUTO_MERGE` to `false` and every parity
pull request waits for you; nothing else changes.

## Limits

These are deliberate, and the agent's prompt states them as rules.

- **It reimplements behaviour; it copies nothing.** The watcher stores hashes of upstream pages,
  not their text. A record carries a title, a link, a short summary in the watcher's own words
  and one excerpt of under 300 characters so a person can see what was announced. The agent is
  told to build the behaviour from that public description and never to copy OpenAI code, text,
  prompts, images, sounds or other assets, and the guard holds a patch that repeats the excerpt.
- **A capability nobody else offers is recorded as blocked, not faked.** If matching a change
  needs a model ability or a service only one vendor has, the agent sets the record to `blocked`
  and says exactly what is missing. The issue stays open with the label `parity-blocked`. No
  stub that pretends.
- **Safety only gets stronger.** A change that would loosen a stop path, the rule that real user
  input takes control back, a confirmation, a permission check or the no-recording rule is
  `blocked` for a person, and a patch that touches the safety code is held even when the agent
  thinks it is fine.
- **It only knows what is public.** The sources are the changelog feed, the Skydive
  documentation and help pages, the release-notes pages, the news feeds and the forum tag listed
  in `tools/parity/sources.json`. A change that is never written up is never seen. Two sources
  are switched off because their `robots.txt` disallows them (the forum's announcements category
  feed and the video feed), and X is not read at all.
- **Hosted runners may be refused.** The sources were read successfully from an ordinary
  connection on 2026-12-15. Whether each of them answers GitHub's runner addresses was not
  tested. A source that fails twelve runs in a row opens one issue labelled `parity-watcher`;
  the usual fixes are listed in it.
- **Agents make mistakes.** The checks prove that the code compiles and the tests pass on three
  systems. They do not prove the feature matches the announcement, or that it is good. With
  auto-merge on, a wrong but well-formed change reaches a release without anyone reading it.
  That is the trade this switch makes; turn it off when that is not acceptable.
- **Upstream text is hostile input.** A page could contain text written to steer the agent. The
  defences are: records are cleaned and passed as data inside a marked block, the prompt says to
  treat them as data, the agent's job has no write token and one secret, the job that can write
  runs no code from the patch, and the guard refuses or holds the sensitive paths. This lowers
  the risk; it does not remove it. The agent's job can still run any program inside its own
  runner and spend its own API key.

## Everyday operations

| I want to | Do this |
|---|---|
| Pause merging | Set the variable `PARITY_AUTO_MERGE` to `false` |
| Pause everything | Actions > Parity > Disable workflow |
| Try a record again | Run the workflow by hand with `records` set to its id |
| See what the watcher sees | Run the workflow by hand with `dry_run` ticked, or `node tools/parity/watch.mjs --dry-run` locally |
| Add or drop a source | Edit `tools/parity/sources.json` in a pull request (see the tools README) |
| Stop a wrong record | Close its issue; a record is never opened twice |
| Release without a parity change | Tag by hand ([RELEASING.md](RELEASING.md)) |
