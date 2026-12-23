---
title: Answering a ping keeps a sleep-on-idle host awake even though the hub does not count it as activity
date: 2026-12-23
confidence: high
suggested_doc: server-mode-railway
related_paths:
  - services/hub-rs/src/socket.rs
  - services/hub-rs/src/services/topology/idle_host.rs
promoted: false
---

# Answering a ping keeps a sleep-on-idle host awake even though the hub does not count it as activity

## Observation
The hub skips WebSocket pings, so they move neither quiescence nor `IdleHost`. But the platform behind server mode sleeps a container that sends no packets, and a pong is one. A ping every 10 seconds would keep such a host up for good while its hub reports QUIESCED.

## Recommendation
Read `sleepsWhenIdle` from the hello before adding any keep-alive, and ping such a hub only while it owes an answer (`socket::Watch`).
