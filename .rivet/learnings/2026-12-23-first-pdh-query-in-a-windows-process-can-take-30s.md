---
title: The first PDH query in a Windows process can take 30 seconds
date: 2026-12-23
confidence: high
suggested_doc: hub-work-queue
related_paths:
  - services/hub-rs/src/services/scheduling/host_resources.rs
  - services/hub-rs/src/runtime/cleanup.rs
promoted: true
---

# The first PDH query in a Windows process can take 30 seconds

## Observation
sysinfo's `refresh_cpu_usage` opens a PDH query on Windows. On `windows-latest`
the first one in a process took about 0.22 s idle, 1.5 s with 16 busy threads and
30 s with 64; every later one, on a new `System` too, took under 1 ms.
`GetSystemTimes` took about 0.1 ms throughout.

The work queue samples on the blocking pool as soon as a hub is ready, and
aborting its task does not stop the sample, so a hub stopped soon after starting
overran its two-second shutdown limit. That set a process-wide flag nothing
cleared, and about 130 hub tests were refused. Blocking work started by a task
the shutdown aborts must be short, or be cancelled and joined.
