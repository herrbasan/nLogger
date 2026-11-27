# nLogger

Zero-dependency structured logger, shipped twice with the same on-disk format:

- **Node** — `src/logger.js`, an ESM module consumed as a git submodule.
- **Rust** — `rust/`, the `nlogger` crate (`v0.1.0`), consumed from a git tag.

Both write one `logs/` directory, so Node and Rust services land in the same
rolling JSONL log and the same log viewer. Part of **The Machine**, the personal
lab that precedes the open-source **n000b.org** platform.

## Node — usage as Git Submodule

### 1. Add to your project

```bash
# In your project root
git submodule add https://github.com/herrbasan/nLogger.git vendor/logger
git submodule update --init --recursive
```

### 2. Create a wrapper (recommended)

Create `src/utils/logger.js` in your project:

```javascript
// src/utils/logger.js
// Wrapper for the logger submodule

import { createLogger, getLogger, resetLogger } from '../../vendor/logger/src/logger.js';

export { createLogger, getLogger, resetLogger };
```

### 3. Use in your code

```javascript
import { getLogger } from './utils/logger.js';

const logger = getLogger();

logger.info('Server started', { port: 3000 }, 'System');
logger.error('Database failed', err, null, 'Database');
```

## Updating the Logger

```bash
# Update to latest
cd vendor/logger
git pull origin main
cd ../..
git add vendor/logger
git commit -m "Update logger submodule"
```

## Project Structure

```
your-project/
├── src/
│   └── utils/
│       └── logger.js      # Wrapper that imports from submodule
├── vendor/                # Git submodules
│   └── logger/
│       └── src/
│           └── logger.js  # The actual logger
└── logs/                  # Log output directory
```

## Log Format

### Session Logs

Session files are created for each application run. One file per session.

```
[2026-03-22T14:33:26.713Z] [INFO] [ModelRouter] Message {"key":"value"}
```

Format: `[timestamp] [LEVEL] [TYPE] message {JSON metadata}`

### Main Logs (Combined Rolling Log)

All entries are also written to a combined rolling log in JSON Lines format.

```
{"ts":"2026-03-22T14:33:26.713Z","level":"INFO","type":"ModelRouter","msg":"Message","meta":{"key":"value"},"session":"gw-1ixp0h"}
```

Format: JSON with `ts`, `level`, `type`, `msg`, `meta`, and `session` fields.

The main log rolls by size (default 10MB) into `main-0.log`, `main-1.log`, etc. Use `jq` to parse:

```bash
cat logs/main-0.log | jq 'select(.level == "ERROR")'
cat logs/main-0.log | jq 'select(.session == "gw-1ixp0h")'
```

## Configuration

### Environment Variables

```bash
LOG_LEVEL=info          # debug|info|warn|error (default: info)
LOG_RETENTION_DAYS=7    # Days to keep session logs (default: 1; 0 disables pruning)
```

These two are the only variables the code reads. There is no `DEBUG` or
`NODE_ENV` switch — set `LOG_LEVEL=debug` for verbose output. Invalid values fall
back to the defaults in Node; the Rust crate fails loudly instead.

### Constructor Options

```javascript
createLogger({
    logsDir: '/path/to/logs',           # Log directory (default: ../../logs)
    sessionPrefix: 'gw',                 # Session ID prefix (default: 'gw')

    // Combined rolling log options
    enableMainLog: true,                # Enable main log (default: true)
    mainLogPrefix: 'main',               # Main log prefix (default: 'main')
    maxFileSizeBytes: 10 * 1024 * 1024, # Max size per main log file (default: 10MB)
    maxMainLogFiles: 10,                # Max main log files to keep (default: 10)
    flushIntervalMs: 1000,               # Force flush interval (default: 1000ms)
})
```

## Log File Structure

```
logs/
├── 2026-03-22-08-57-55-gw-1ixp0h.log   # Session file (one per session)
├── 2026-03-22-14-30-00-gw-2klmnp.log   # Another session
├── main-0.log                           # Current main log (combined)
├── main-1.log                           # Older main log
├── main-2.log                           # Even older
└── ...
```

- **Session files**: Auto-deleted after `LOG_RETENTION_DAYS`
- **Main logs**: Rolling by size, oldest pruned when exceeding `maxMainLogFiles`

## Rust Crate (`rust/`, `v0.1.0`)

The Rust crate is the second implementation of the same format — identical JSONL
key order, same rolling ring, same sanitization. It has **zero dependencies by
default**; `serde_json` is optional and exists only for the `*_json` helpers and
`Meta::from_serde`.

```rust
use nlogger::{Config, Level, Logger, Meta};

let log = Logger::new(
    Config::new("ndb", "D:/DEV/nDB/logs")
        .with_level(Level::Info)
        .with_retention_days(1)
        .with_env_overrides()?,   // LOG_LEVEL / LOG_RETENTION_DAYS win if set
)?;
log.info_meta("Http", "request", Meta::new().field("status", 200u16));
```

### Consuming the crate

Pin a tag, never a branch:

```toml
[dependencies]
nlogger = { git = "https://github.com/herrbasan/nLogger", tag = "v0.1.0" }
# with the optional helpers:
# nlogger = { git = "https://github.com/herrbasan/nLogger", tag = "v0.1.0", features = ["serde_json"] }
```

Cargo resolves the package named `nlogger` inside the repo even though the crate
lives in `rust/`.

### Local `[patch]` workflow

To iterate against a local checkout without changing the manifest's pin, add a
git-ignored `.cargo/config.toml` in the **consuming** workspace:

```toml
[patch."https://github.com/herrbasan/nLogger"]
nlogger = { path = "D:/DEV/nLogger/rust" }
```

Never commit the patch file — a stale path patch silently ignores the tag. Bump
and remove the `[patch]` together, or neither.

### Tests

```powershell
cargo test --manifest-path D:\DEV\nLogger\rust\Cargo.toml
cargo test --manifest-path D:\DEV\nLogger\rust\Cargo.toml --features serde_json
node D:\DEV\nLogger\test\parity.mjs
```

`test/parity.mjs` runs both implementations into temp dirs and compares JSONL
key order, values, session lines, rotation and truncation. All three commands
must be green before committing.

Full crate behaviour, divergences and the design rationale:
[`Agents.md`](Agents.md).
