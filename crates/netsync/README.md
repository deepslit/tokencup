# tokencup-netsync

Call `NetSync::start` when the user enables sync and stop or drop the handle when they disable it. Supply the stable
device ID from B37 in `NetConfig::new(data_dir, device_id, device_name)`. Set the metadata and network options from
app settings. The default listener is dual stack on port 47321, with a fallback to an ephemeral port when busy.
`local_addr()` exposes the bound port. An IPv4 loopback bind disables mDNS and limits outbound connections and
name resolution to that same loopback address.

Implement `SummaryStore` with monotonic revisions and an atomic, idempotent `apply`. `forget` clears received data
and the outbound acknowledgement cursor for the device. Call `notify_changed()` after a local summary commit.
Dispatch the blocking pairing, probing, unpairing, and shutdown calls on a background thread. Consume
`NetEvent::{Discovered, Updated, Lost}` and read a fresh snapshot with `devices()` for each UI refresh. Set the
project-name sharing policy in the `SummaryStore` adapter that builds the delta.

Pair using `PairTarget::Device` for a discovery row or `PairTarget::Address` for a manually entered address. The
stored peer state includes public keys and received revisions. The static private key lives in the OS credential
store. On Linux, first startup without an accessible credential service uses a file with mode 0600. If the service
becomes available, startup migrates the file's key into it. `key_storage()` exposes the active back end. Pairing
codes are in memory for the lifetime of a pairing offer. Fingerprints represent eight digest bytes as two groups
of eight hex digits.

## Validation

The regular tests use synthetic summaries and injected keys, bind IPv4 loopback only, and skip mDNS. On Windows,
measure the 60-second idle window independently with:

```text
cargo test -p tokencup-netsync --offline tests::idle_cost_60_seconds -- --ignored --exact --nocapture
```

The measurement reports process CPU time, total and netsync worker thread counts, and completed worker wait branches
while both peers are paired and idle. The LAN-only `mdns_browse_announce_and_remove` test is ignored because it joins
multicast and can trigger a Windows Firewall prompt.

The [sync lab](../synclab/README.md) provides a headless runner for two hosts. Its [failure matrix](../synclab/SYNC-MATRIX.md)
covers the loopback fault tests and lists probes for network conditions that require two hosts.
