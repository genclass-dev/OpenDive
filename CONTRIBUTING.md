# Contributing to OpenDive

Issues and pull requests are welcome. For a problem that lets OpenDive act past its safety
checks or leak a key, do not open an issue: see [SECURITY.md](SECURITY.md).

## Build

You need [Rust](https://rustup.rs) 1.92 or later (CI uses 1.100.1) and, for the tool tests,
Node 22.

```bash
git clone https://github.com/genclass-dev/OpenDive && cd OpenDive
```

```bash
cargo build -p opendive-cli
```

```bash
cargo run -p opendive-cli -- bench --floor
```

The last command runs the practice tasks with no model, so it shows that the build works. The
desktop app is the crate `opendive-app`; the [README](README.md#the-desktop-app) shows how to
run it. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) says what each crate does.

## The checks a change has to pass

CI (`.github/workflows/ci.yml`) runs these four on Linux for every pull request. Run them
before you open one:

```bash
cargo fmt --all --check
```

```bash
cargo clippy --workspace --exclude opendive-app --all-targets --locked -- -D warnings
```

```bash
cargo test --workspace --exclude opendive-app --locked
```

```bash
node --test "tools/parity/test/*.test.mjs" "tools/release/test/*.test.mjs"
```

The desktop app is left out on Linux only. On a Mac or a Windows PC drop
`--exclude opendive-app` to check and test it too, which is what CI does on its macOS and
Windows runners. CI also type-checks the workspace for Windows from Linux and treats every
warning as an error (`RUSTFLAGS=-D warnings`). The full list of jobs is in
[docs/RELEASING.md](docs/RELEASING.md#ci).

## The practice desktop

You do not need a real app, a key or a model to work on the loop.

- `opendive bench --floor` runs the six practice tasks (`note`, `settings`, `export`, `search`,
  `form`, `tabs`) on a fake desktop with a scripted reply. It needs no model and touches nothing
  on your computer.
- `opendive demo [scenario]` shows your model doing one of those tasks, and `opendive bench`
  times it. Both need a model: a key, or a server on your machine.

The fake desktop is in `crates/core/src/fake.rs` and the practice tasks are in
`crates/bench/src/lib.rs`.

## Tests never touch the real screen

A test must not read the real screen, move the real pointer, press real keys, open a window,
ask for a permission or call a live model. Use the fake desktop and a scripted model
(`opendive_core::fake`). For a model provider use the fake server in
`crates/model/tests/wire.rs`, which replays the streams the real services send. Code that can
only be proven on a real machine is tried by hand and said to be so in the pull request.
