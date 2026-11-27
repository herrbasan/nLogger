import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createLogger, resetLogger } from '../src/logger.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');
const rustDir = path.join(repoRoot, 'rust');

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'nlogger-parity-'));
const jsLogs = path.join(tmpRoot, 'js');
const rustLogs = path.join(tmpRoot, 'rust');
const rustRollLogs = path.join(tmpRoot, 'rust-roll');
fs.mkdirSync(jsLogs, { recursive: true });
fs.mkdirSync(rustLogs, { recursive: true });
fs.mkdirSync(rustRollLogs, { recursive: true });

try {
    // 1. Emit reference events with JS nLogger
    process.env.LOG_LEVEL = 'debug';
    resetLogger();
    const jsLogger = createLogger({
        logsDir: jsLogs,
        sessionPrefix: 'parity',
        enableMainLog: true,
        flushIntervalMs: 50,
    });
    jsLogger.debug('boot sequence', {}, 'System');
    jsLogger.info('server ready', {}, 'System');
    jsLogger.info('request complete', { status: 200, ok: true, path: '/health' }, 'Http');
    jsLogger.warn('line one\nline two\twith   spaces', {}, 'Parser');
    jsLogger.error('write failed', null, { code: 'E_IO', retry: false }, 'Database');
    jsLogger.close();

    // Wait briefly for Node WriteStream 'end' to flush to disk
    await new Promise((r) => setTimeout(r, 150));

    // 2. Emit identical events with Rust nlogger
    execFileSync(
        'cargo',
        ['run', '--quiet', '--manifest-path', path.join(rustDir, 'Cargo.toml'), '--example', 'emit_parity', '--', rustLogs, rustRollLogs],
        { stdio: 'inherit' },
    );

    const readJsonl = (file) =>
        fs
            .readFileSync(file, 'utf8')
            .split(/\r?\n/)
            .filter(Boolean)
            .map((line) => JSON.parse(line));

    const jsEntries = readJsonl(path.join(jsLogs, 'main-0.log'));
    const rustEntries = readJsonl(path.join(rustLogs, 'main-0.log'));

    assert.equal(rustEntries.length, jsEntries.length, 'entry count mismatch');
    assert.equal(rustEntries.length, 5);

    const tsPattern = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;
    const sessionPattern = /^parity-[a-z0-9]{6}$/;

    for (let i = 0; i < jsEntries.length; i++) {
        const j = jsEntries[i];
        const r = rustEntries[i];
        assert.deepEqual(Object.keys(r), Object.keys(j), `key order/set mismatch on entry ${i}`);
        assert.match(r.ts, tsPattern, `invalid RFC3339 ts on entry ${i}: ${r.ts}`);
        assert.match(r.session, sessionPattern, `invalid session id: ${r.session}`);
        assert.equal(r.level, j.level, `level mismatch on entry ${i}`);
        assert.equal(r.type, j.type, `type mismatch on entry ${i}`);
        assert.equal(r.msg, j.msg, `msg mismatch on entry ${i}`);
        assert.deepEqual(r.meta, j.meta, `meta mismatch on entry ${i}`);
    }

    // 3. Verify Rust human session log format
    const rustSessionFiles = fs
        .readdirSync(rustLogs)
        .filter((f) => f.startsWith('parity-') && f.endsWith('.log'));
    assert.equal(rustSessionFiles.length, 1, 'expected one Rust session log file');
    const sessionLines = fs
        .readFileSync(path.join(rustLogs, rustSessionFiles[0]), 'utf8')
        .split(/\r?\n/)
        .filter(Boolean);
    assert.equal(sessionLines.length, 5);
    const humanLineRe = /^\[[^\]]+\] \[(DEBUG|INFO|WARN|ERROR)\] \[[^\]]+\] .+$/;
    for (const line of sessionLines) {
        assert.match(line, humanLineRe, `bad human session line: ${line}`);
    }

    // 4. Verify rolling ring buffer + oversized JSONL validity
    const rollFiles = fs
        .readdirSync(rustRollLogs)
        .filter((f) => /^main-\d+\.log$/.test(f))
        .sort();
    assert.ok(rollFiles.includes('main-1.log'), 'expected rotated main-1.log');
    assert.ok(rollFiles.includes('main-2.log'), 'expected rotated main-2.log');
    assert.ok(!rollFiles.includes('main-3.log'), 'maxMainLogFiles=3 cap exceeded');

    let sawTruncated = false;
    for (const file of rollFiles) {
        const lines = fs
            .readFileSync(path.join(rustRollLogs, file), 'utf8')
            .split(/\r?\n/)
            .filter(Boolean);
        for (const raw of lines) {
            const parsed = JSON.parse(raw);
            assert.match(parsed.ts, tsPattern);
            if (parsed.type === 'Oversize') {
                assert.ok(parsed.msg.includes('… [TRUNCATED]'), 'expected truncation marker');
                sawTruncated = true;
            }
        }
    }
    assert.ok(sawTruncated, 'oversized line must be truncated and preserved, never dropped');

    // 5. Verify nPM logReader.js compatibility when present
    const npmReaderPath = 'D:\\DEV\\nPM\\src\\logReader.js';
    if (fs.existsSync(npmReaderPath)) {
        const require = createRequire(import.meta.url);
        const { readLogs } = require(npmReaderPath);
        const result = readLogs(rustLogs, { includeRotated: true });
        assert.equal(result.lines.length, 5, 'nPM logReader must parse all 5 Rust entries');
        const rollResult = readLogs(rustRollLogs, { includeRotated: true });
        assert.ok(rollResult.lines.length >= 2, 'nPM logReader must read rotated Rust main-*.log files');
        assert.equal(rollResult.hasRotated, true);
        console.log('nPM logReader.js compatibility: PASS');
    }

    console.log('JS-vs-Rust nLogger JSONL parity: PASS');
} finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
}
