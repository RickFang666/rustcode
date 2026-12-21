# Benchmark Report

> Date: 2026-12-21
> Conclusion: **No formal same-machine comparison against VS Code or rscode exists yet. Do not claim that RustCode is faster.**

## Current RustCode microbenchmarks

```powershell
cargo run -p rc-app --release --offline -- bench
```

Latest reference run (Windows 11 x64, Rust stable MSVC, release profile):

| Benchmark | Iterations | Mean | Throughput |
|---|---:|---:|---:|
| buffer/edit+undo | 2000 | 10.843 µs/iter | 92,221 ops/s |
| syntax/plain | 50 | 485.288 µs/iter | 2,061 ops/s |
| search/rg-like | 3 | 5.274 ms/iter | 190 ops/s |

Caveats: background processes (GUI/rust-analyzer) were not isolated, CPU model/power plan/cache state were not captured, and the syntax row uses the lightweight highlighter rather than tree-sitter. These numbers track local regressions only.

## Formal comparison protocol (next)

1. Same machine, power plan, OS build and closed background apps.
2. Record CPU/RAM/SSD/OS/Rust/Node/Electron versions and exact RustCode/VS Code/rscode commits.
3. Small (~1k), medium (~20k), large (~100k) file workspaces; 10 MB and 100 MB single files.
4. Separate cold and warm starts; at least 20 samples; publish median, P95, P99 and raw CSV.
5. Measure startup-to-interactive, keystroke latency P99, scroll frame time P99, idle/open/search RSS, large-file open/highlight/save, search throughput, LSP completion/definition/references/format latency, Git status/diff latency and binary size.

Optimization changes that regress a tracked metric by more than 10% should be blocked until explained or fixed.
