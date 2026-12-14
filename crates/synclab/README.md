# Tokencup sync lab

`synclab` runs the Tokencup transport and compressed SQLite summaries from a synthetic event stream. It is a separate development binary. It stores its identity, database, and control endpoint under `<data>/synclab-v1`. Use a fresh temporary directory on each host. On Windows, choose one under your own account with a private ACL. Delete those directories after the run.

Build with the offline cache.

```sh
cargo build --offline -p synclab
```

Run one foreground process per host over SSH. Each process emits one JSON line per device event, a ready line with the actual sync port, and a status line on startup and every 10 seconds. Status includes peer link, reachability, cumulative bytes in each direction, last sync, last error, and received revision. Logs omit addresses and pairing codes. The local pairing and code commands use the same `--data` directory as their server.

```sh
# Host A
synclab serve --data "$LAB_A" --name Lab-A --port 47322 --days 365

# Host B
synclab serve --data "$LAB_B" --name Lab-B --port 47322 --days 30

# Second SSH session to A. Read the six-digit code from the JSON response.
synclab code --data "$LAB_A"

# Second SSH session to B. Use A's address and the port reported in its ready line.
synclab check --address "$A_ADDRESS"
synclab pair --data "$LAB_B" --address "$A_ADDRESS" --code "$PAIR_CODE"
```

Both `pair` and `check` accept an IP or an IP with a port. A bare IP uses 47322. Use brackets when supplying a port with an IPv6 address. A busy sync port falls back to an ephemeral port. Use `--port 0` for automatic assignment and `--bind 127.0.0.1` for a two-process loopback run. Default binding listens on the host's interfaces subject to the transport's private-network policy. Manual mode is the default. Use `--mdns` on both hosts when exercising discovery on the test LAN. The operating system can ask to allow inbound traffic on a non-loopback listener.

`check` reports `ok` with round-trip time and the advertised public-key fingerprint. It can also report `refused`, `timed_out`, `wrong_peer`, or `unreachable`. Comparing `--fingerprint` with the destination's status output detects a different Tokencup listener at the expected port. A probe checks the discovery exchange. Pairing and sync validate identity cryptographically.

Stop with Ctrl+C. Restart with the same directory and `--days` to preserve the identity, revisions, and pins. Use different directories for distinct devices. The lab generates 12 synthetic events per day and accepts 0–370 days. Pairing codes expire after two minutes. Keep the input code out of recorded shell histories or logs.

For a two-host run, record the ready ports, one probe in each direction, and the interval from pairing until both devices report the expected inbound revision. Repeat with the hosts on the relevant Wi-Fi profiles and with or without the VPN. Check reachability in both directions after changing a route or renewing an address. Compare `--mdns` discovery and manual IP reachability separately.

See [the failure matrix](SYNC-MATRIX.md) for measured loopback behavior and diagnostics to exercise on the test LAN.
