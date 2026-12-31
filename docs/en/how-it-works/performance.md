# Performance

kuku handles long conversations with a tiny resource footprint: on an ARM64 Linux device with just **371 MiB of RAM**, it opens a Session with over **1,000 turns**, pages through older history, and continues the conversation in the same Session.

## Idle processes

| Process | Ready state before sampling | Idle RSS | Proportional memory (PSS) |
| --- | --- | ---: | ---: |
| `kuku server` 0.1.0 (`84bdfa23`) | HTTP listener ready | **16.5 MiB** | 14.4 MiB |
| Codex CLI 0.171.0 `app-server` | WebSocket listener ready | 78.0 MiB | 66.9 MiB |
| Pi 1.5.2 | RPC `get_state` responded | 110.3 MiB | 107.8 MiB |
| Claude Code 2.1.283 | Stream JSON `initialize` responded | 179.5 MiB | 177.4 MiB |

- **Conditions:** Medians from 3 fresh processes per program on the same WSL2 Linux x86-64 host, isolated data directories, no requests, sampled 1 second after reaching ready state. kuku was a glibc release build (`opt-level = 2`, embedded Web UI); Codex used its native musl CLI; Pi ran `--mode rpc --no-session --offline`; Claude Code ran stream JSON print mode with persistence and nonessential network traffic disabled. Figures cover only the idle modes listed above.

## Reopening a large Session

Journal sealing compresses older history into independent frames with an inline checkpoint, so reopening reads the checkpoint and tail directly instead of scanning the entire file.

| Metric | Plain journal | Sealed journal |
| --- | ---: | ---: |
| Journal file size | 509 MiB | 65 MiB |
| Reopen median | 2.62 s | **157 ms** |
| Peak process RSS on reopen | 13.7 MiB | 14.1 MiB |
| Cumulative peak RSS through message rewind | 23.2 MiB | 24.7 MiB |
| Journal reads on reopen | 4,073 | **12** |
| Journal bytes read on reopen | 509 MiB | **274 KiB** |
| Steady short turn | 192 ms | 188 ms |
| SDK latest 40 events (`events_before`) | 0.49 ms | 1.68 ms |

- **Scope and safety:** Measures only the SDK process (active Agents, loaded context, and tool subprocesses add memory). Timings are medians of 3 paired fresh-process runs on Linux (warm page cache, same size-optimized release profile, fixed model adapter); read counts come from a separate syscall trace. Synthetic history contains repeated logs that compress well; first sealing took about 3 s, and paging decompresses only traversed frames. Killing the Linux process before and after atomic publication preserved all **198,454** committed events. [Evidence and conditions](https://github.com/Cloud370/kuku/issues/151#issuecomment-7075736730) · [Long Session profile](../contributing/testing-advanced.md#long-session-profile)

### TUI resume

- **Sealed journal:** In a separate WSL2 warm-page-cache run over the same logical history, selecting the sealed **509 MiB** Session displayed the first page in **50 ms** with a server peak of **20 MiB RSS** (an earlier build took **3.61 s** and **1.09 GiB RSS** on the same fixture).
- **Unsealed journal:** The server uses the SDK history view for visibility and Turn numbering and reads bounded event pages; an unsealed journal needs an initial streaming scan to build the view, reaching the first page in **2.15 s** with a server peak of **18.5 MiB RSS**.

## Low-memory ARM64 device

- **Device and sample:** Quad-core Snapdragon 410 with **371 MiB** RAM and **256 MiB** swap reported by Linux. Opening the Session in the terminal, sending the next turn over HTTP, and paging older history mid-request received normal replies from a local simulated model with **0** OOM kills. [Tested build](https://github.com/Cloud370/kuku/commit/327212582ee4025f8d9360934e494801fcbe7fef)
- **Stress fixture:** One Session with **1,071 turns, 2,142 visible messages, 27,279 tool calls, and 189 context compactions**; user messages and final assistant replies total about **206,000 tokens** (`o200k_base`); roughly **198,000** events total (tool results and context records account for about 62% of bytes), **509 MiB** before sealing and **65 MiB** after sealing. [Tokenizer](https://github.com/openai/tiktoken)

| Measurement | Result |
| --- | ---: |
| Peak server RSS | **21.6 MiB** |
| Peak terminal client RSS | **12.7 MiB** |
| Older conversation pages during active request (40 entries/page) | **72–153 ms** per page |
| Listing Session with journal evicted from page cache | **316 KiB read from disk**, 0 writes |
| Listing Session again with warm cache | **0 disk reads or writes** |

- **Collection notes:** Only this journal's Linux page cache was evicted before the first listing; disk I/O uses the server process's `read_bytes` / `write_bytes` counters; paging numbers come from four regular transcript pages in one run. [Linux I/O counters](https://docs.kernel.org/6.17/filesystems/proc.html#proc-pid-io-display-the-io-accounting-fields)

## Download and installation

Each platform publishes a single archive: `.tar.gz` for Linux / macOS and `.zip` for Windows (including Windows PowerShell 5.1). The installer prints download size when present in the manifest, displays progress in interactive terminals, retries transient failures, verifies SHA-256 before installing, and transfers **0 bytes** when reinstalling from a matching cached entry. [Install kuku](../start/install.md)

| Linux local format comparison | Download size | Extraction median |
| --- | ---: | ---: |
| gzip (release format) | 11.35 MiB | 151 ms |
| xz (comparison format) | 8.05 MiB | 410 ms |

Both archives contained the same Linux glibc release binary, measured with a warm page cache. gzip favors extraction speed and works in minimal Linux environments with standard gzip tools.
