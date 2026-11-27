# nLogger — LLM briefing

Zero-dependency structured logger shipped in two implementations that write the
same on-disk format, so Node services and Rust services land in one log
directory and one log viewer (nPM's `logReader.js`).

Part of **The Machine** — the personal lab that precedes the open-source
**n000b.org** platform.

| Path | What it is |
|---|---|
| `src/logger.js` | Node ESM module — the reference implementation |
| `rust/` | `nlogger` crate (Rust 2021, MSRV 1.75) — JSONL/rolling-file parity |
| `rust/examples/emit_parity.rs` | Emits a fixed event set for the parity test |
| `test/parity.mjs` | Byte/semantics parity check JS ↔ Rust ↔ nPM reader |
| `README.md`, `QUICKSTART.md`, `SETUP.md` | Node usage / submodule setup (human-facing) |

Node consumers import it as a git submodule; Rust consumers take the crate from
a git tag (see *Consuming the Rust crate*).

## On-disk contract (both implementations)

- **Session log** — one human-readable file per process run.
  Node: `<ISO-ts>-<sessionId>.log` with a banner header.
  Rust: `<sessionId>.log`, no banner (created eagerly at `Logger::new`).
  Line: `[<RFC3339 ms>] [LEVEL] [subsystem] <msg> <meta-json>\n`.
- **Main log** — `<mainPrefix>-0.log` (current) … `-N.log` (older), JSONL,
  one object per line with keys in this exact order:
  `{"ts","level","type","msg","meta"?,"session"}`. `meta` is omitted when empty.
- **Ring buffer** — `main-0` is current; higher index = older. Rotation shifts
  every rotated file up by one, deletes the file at `maxMainLogFiles-1`, then
  `main-0 → main-1`. `maxMainLogFiles` counts `main-0` too.
- **Retention** — session logs older than `retention_days` (mtime) are deleted at
  startup; `main-*.log` is count-managed and never age-pruned. `0` disables.
- Message sanitization (both): CRLF/CR/LF → literal `\n`, TAB → 4 spaces, runs of
  spaces collapsed, trimmed. Meta sanitization (both): values under a binary-ish
  key (`b64_json`, `base64`, `bytesBase64Encoded`, `inlineData`, `data`,
  `buffer`, `blob`) longer than 100 chars → `[BINARY_DATA](N chars)`; any string
  >500 chars that is base64-shaped → same placeholder; other >500-char strings →
  first 200 chars + `... [N chars total]`.
- Level rank is `debug < info < warn < error`. `ERROR` always passes the gate in
  Node (it bypasses `min_level`) — equivalent in Rust because `error` is the
  highest rank, so `rank >= min_level` is always true for it.
- Oversized JSONL entries are truncated, never dropped and never split: Rust
  truncates `msg` to fit `maxFileSizeBytes` (marker `… [TRUNCATED]`), drops meta
  to `{"_truncated":true}`, then shrinks `msg` byte-budget until it fits. Node
  truncates once to 1000 UTF-16 units + `... [TRUNCATED]`. A single entry whose
  fixed fields alone exceed the limit is written oversized — the only
  alternative is losing the event.

## Environment variables (both)

| Var | Default | Notes |
|---|---|---|
| `LOG_LEVEL` | `info` | `debug\|info\|warn\|error` (`warning` also accepted by Rust). Node falls back to `info` on garbage; Rust returns `LoggerError::InvalidLevel` — fail loud. |
| `LOG_RETENTION_DAYS` | `1` | `0` disables pruning. Node falls back on garbage; Rust errors, and rejects values whose day→second conversion would overflow. |

Rust precedence: builder order decides. `Config::new(..).with_level(..).with_env_overrides()?`
→ env wins; `with_env_overrides()?.with_level(..)` → code wins. Node has no
programmatic equivalent, only env.

## Node module (`src/logger.js`)

`createLogger(options)`, `getLogger()`, `resetLogger()`. Options: `logsDir`,
`sessionPrefix`, `enableMainLog`, `mainLogPrefix`, `maxFileSizeBytes` (10 MB),
`maxMainLogFiles` (10), `flushIntervalMs` (1000). Buffered writes with an
unref'd flush timer; `logger.close()` flushes. Methods: `debug/info/warn/error`,
`setLevel`/`getLevel`. `error(message, error, meta, type)` merges
`{error: message, stack}` into meta. `options.console` echoes a line — off by
default.

## Rust crate (`rust/`)

Zero dependencies by default; `serde_json` is an optional feature and the only
dependency (`log_json` / `*_json` helpers, `Meta::from_serde`).

```rust
use nlogger::{Config, Level, Logger, Meta};

let log = Logger::new(
    Config::new("ndb", "D:/DEV/nDB/logs")
        .with_level(Level::Info)              // code default
        .with_max_file_size_bytes(10 * 1024 * 1024)
        .with_max_main_log_files(10)
        .with_retention_days(1)
        .with_main_log(true)
        .with_stdout_echo(true)               // default: true per infra_nlogger.md §6.3 (nPM captures stdout); disable for stdio protocols
        .with_env_overrides()?,               // applied last: LOG_LEVEL / LOG_RETENTION_DAYS win
)?;
log.info_meta("Http", "request", Meta::new().field("status", 200u16));
```

`Logger` is `Clone + Send + Sync`; one `Arc`/`Mutex` per logger, safe across
threads. Writes open-append-close (no long-lived handle) so Windows directory
entries show exact sizes for `statSync()` and rotation never hits a file lock.
Unknown types coerce via `impl Into<Value>` (`From<&str/String/i32/i64/u32/u64/
u16/usize/isize/f32/f64/bool/Option<T>/Vec<T>>`, plus `&serde_json::Value`).

## Consuming the Rust crate

Pin a tag, not a branch:

```toml
[dependencies]
nlogger = { git = "https://github.com/herrbasan/nLogger", tag = "v0.1.0" }
```

Cargo resolves the package named `nlogger` inside the repo even though it lives in
`rust/`. To work against a local checkout without touching the manifest's pin,
add a patch in the *consuming* workspace:

```toml
[patch."https://github.com/herrbasan/nLogger"]
nlogger = { path = "D:/DEV/nLogger/rust" }
```

Remove the `[patch]` before release builds — a stale path patch silently ignores
the tag. Bump the tag and the `[patch]` together or neither.

## Tests

```powershell
cargo test --manifest-path D:\DEV\nLogger\rust\Cargo.toml
cargo test --manifest-path D:\DEV\nLogger\rust\Cargo.toml --features serde_json
node D:\DEV\nLogger\test\parity.mjs
```

`parity.mjs` runs both implementations into temp dirs, compares JSONL
key-order/values, checks the human session lines, the rotation ring and the
truncation marker, and — when `D:\DEV\nPM\src\logReader.js` exists — asserts the
nPM reader parses the Rust output. All three commands must be green before
committing; `rust/` and `test/` need `git add` before the first commit.

## References

- **Canonical convention** — `documentation/The Project/infra_nlogger.md` in MCP
  storage defines the ecosystem-wide logging standard this repo implements
  (§6 covers configuration, stdout echo and file layout; the Rust crate and nMedia
  both point here).
- **Design plan (archived)** —
  `documentation/Workshop/archive/plan_rust-service-transport-and-nhttp.md`
  records the transport/logging decisions that produced `rust/`.

## Known divergences (deliberate, do not "fix" blind)

- Node session files carry a banner header and an ISO-timestamp filename; Rust
  session files do not. `logReader.js` tolerates both.
- Truncation markers: Rust `… [TRUNCATED]` vs Node `... [TRUNCATED]`.
- Rust drops meta to `{"_truncated":true}` before giving up on an oversized
  entry; Node truncates only `msg`.
- `Meta::from_serde` on a non-object wraps it as `{"value": …}`; Node would omit
  a non-object meta entirely.
- Float formatting differs at the extremes (`-0`/`1e-7` style); both remain valid
  JSON and parse to the same numbers.
- No inter-process lock: two processes appending/rotating in one directory can
  interleave or lose a rotated file. One writer per logs directory is assumed.
