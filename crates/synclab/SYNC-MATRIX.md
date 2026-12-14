# Sync failure matrix

The 13 matrix tests bind to IPv4 loopback. A TCP relay drops, resets, delays, throttles, or blackholes connections while leaving both sockets open. The address-move case changes the loopback endpoint and injects a discovery update through the normal discovery state handler. Clock offsets and worker deadlines are advanced in the tests. No multicast or actual network-profile changes are involved.

Pairing results below are the transport messages shown by the CLI. The desktop maps some of them to shorter text. It currently displays `找不到该设备` for an identity mismatch and `版本不兼容` for a protocol mismatch during pairing.

Run the matrix and a separate process for the year-of-data measurement.

```sh
cargo test --offline -p tokencup-netsync tests::matrix -- --nocapture --test-threads=6
cargo test --offline -p tokencup-netsync tests::matrix::first_sync_of_a_year_of_synthetic_usage -- --exact --nocapture
```

The Windows debug matrix completed 13 cases in 48.20 seconds with six test threads. In that run, the year snapshot exchanged 166,840 wire bytes in 4,620 ms from pairing or 2,949 ms after pairing returned. The process peak working set was 37,777,408 bytes. This first-transfer result exceeded the 2-second budget. The peak includes all concurrent tests in that process.

| Measured case | Wall time |
| --- | --- |
| Restart both ways, including lost-ACK checks | 21,529 ms across two cases |
| Simulated 10-minute outage and recovery | 4,769 ms |
| Address refresh after the stale endpoint fails | 2,251 ms |
| Cleanup after the revoked peer restarts | 3,149 ms |
| Recovery after releasing the SQLite lock | 5,629 ms |
| Transfer at 100 KB/s with relay delay | 18,256 ms including pairing |

| Scenario | Observed behavior | User-visible result | Recovery |
| --- | --- | --- | --- |
| Restart sender or receiver mid-transfer | Drop or reset after 96,000 bytes. The partial frame creates no receive cursor or acknowledgement. A restarted node retains its pin and configured address. | `无法连接设备，请检查对方同步、网络和地址` on the interrupted session. | Reconnect sends the missing revision. If the sender stays running, its 60 s push window still applies. An authenticated receive cursor also restores an acknowledgement lost during disconnect. |
| Silent peer for 10 minutes | The relay stops forwarding mid-frame with both sockets open. The receiver's record deadline is 10 s. The sender may spend additional time waiting for bytes queued in TCP to drain. The test advances clocks over the outage. | `设备连接超时，请检查对方是否在线以及防火墙设置`. A manual-only row goes offline. | A pending manual retry synchronizes after forwarding resumes. Retry delay starts at 5 s and is capped at 300 s. |
| Manual endpoint becomes stale | The obsolete endpoint refuses traffic. An injected announcement for the existing ID and fingerprint supplies a working endpoint. | Connection error while stale. Successful sync clears the error and updates the address. | A fresh announcement or successful manual probe schedules sync. A stable hostname can resolve to a new address on retry. A numeric address alone has no way to locate the new one. |
| Clock offset of ±5 min or ±1 day | The display expiry follows the host's wall clock. The offer expires after 120 s of monotonic time. A higher revision with an earlier generation timestamp still applies. | An expired offer returns `对方未开启配对或配对码已过期，请获取新配对码`. The revision change clears normally. | Request a fresh offer after expiry. No action is needed for revision ordering. |
| Older or newer protocol and app versions | Incompatible major versions reject pairing and authenticated sync. Different app versions converge when the wire version is the same. | `同步协议版本不兼容，请将两台设备更新至兼容版本`. | Use compatible builds. A subsequent compatible connection clears the error. |
| Simultaneous pairing | One offer on each node and two concurrent join requests converge to one pin at each end. | Both calls return paired. | No intervention. |
| Wrong-code lockout | Five failures decrement the displayed count to zero, then lock new offers for 600 s. | `配对码错误，剩余 … 次尝试`, then `配对失败次数过多，请 10 分钟后重试`. | Generate a new code after the lock expires. |
| Unpair while the peer is offline | Local state is removed immediately. The returning peer receives an authenticated rejection and forgets its pin, received summaries, and acknowledgement. | `已在对方取消配对` | Cleanup occurs on the first successful reconnect. Sync can resume after explicit re-pairing. |
| Three devices in a full mesh | All six peer directions converge. Each of the two remaining nodes unpairs the third. An update between the survivors reaches only the still-paired peer. | The remote-unpair message appears on the removed node. The two remaining nodes keep their link. | No intervention for the remaining link. Revocation applies to each pair separately. |
| Copied device ID | Self-pairing and replacement of an existing ID by a different key fail. An exact clone of both ID and key is accepted as the already-pinned installation. | A rejected pair shows `设备身份不符，请核对地址和指纹，并检查是否复制了同步数据`. An exact clone produces no collision warning. | Initialize a fresh identity for the copy and pair again. See the proposed migration flow below. |
| First sync of 365 days | 4,380 synthetic usage events pass through the production SQLite, compression and encrypted transport paths. The receiver acknowledges the full revision. | The peer stays paired and its exchanged byte counts and last sync update on completion. | One exchange. The test logs elapsed time, wire bytes, and Windows process peak working set. |
| Receiver database busy | A second SQLite writer holds a write lock. The receiver adapter's write fails immediately. No partial revision or ACK is recorded. | Receiver shows `无法读写同步摘要，请检查数据库是否被占用或磁盘是否已满`. The sender sees an interrupted connection. | Release the write lock. A pending retry sends the same revision after the push window. |
| 100 KB/s link | A 1,060,000-byte payload crosses a link paced at 100,000 bytes/s with an extra 10 ms relay delay. Ten-second per-record and 180-second per-frame deadlines allow the exchange. | Paired with a successful sync and no last error. | No intervention while records keep arriving within budget. |

## Diagnostics panel input

| Failure | Detectable symptom | Panel test | Suggested message |
| --- | --- | --- | --- |
| Sync is disabled or the listener failed | No ready listener or no loopback response | Show configuration and actual listener port. Probe local TCP and expect a Tokencup beacon. | 请开启设备同步，并确认本机已监听显示的端口。 |
| Port in use | Actual listener port differs from configured port | Compare configured port and bound port. Probe the bound port. | 默认端口已被占用，请在对方设备使用当前显示的端口。 |
| Public Wi-Fi profile, guest isolation, or inbound firewall | Local probe succeeds, but a peer gets refused or times out | Probe the listener via a LAN address locally, then probe in both directions from the two hosts. Record the network profile separately. | 本机监听正常，但对方无法访问。请检查防火墙的当前网络配置和访客网络隔离。 |
| VPN or TUN route change | Active interface or route changes. Peer times out or reports unreachable. | Show active local addresses and interface, then probe the peer directly with the current VPN route. Repeat on the other host. | 当前路由无法连接对方，请检查 VPN 是否允许此地址和端口。 |
| Multicast blocked | An IP probe succeeds while mDNS sees no peer | Compare bounded mDNS observation with a direct TCP beacon probe. | 手动地址可达，但未发现局域网广播。请手动添加对方地址。 |
| DHCP change or stale manual port | A saved endpoint is unreachable or returns an unexpected fingerprint | Probe the saved endpoint and the most recent discovery endpoint, comparing fingerprints with the pin. | 已保存地址可能已变更，请使用新地址并核对设备指纹。 |
| Copy or wrong peer | Device ID or pinned fingerprint disagrees with the observed peer | Compare the advertised ID and fingerprint. Explain that an exact copied identity cannot be disambiguated by this probe. | 设备身份不一致，请核对指纹。复制数据后请为新设备建立独立身份。 |
| Major-version skew | Beacon is reachable but the wire major differs | Show local and advertised major. Confirm the result on authentication. | 同步协议版本不兼容，请更新两台设备。 |
| Receiver storage failure | Authenticated peer is reachable and the receiver reports summary failure | Show receiver's last error and revision progress. Check writability and free space locally. | 设备可达，但无法写入同步摘要。请检查数据库占用和磁盘空间。 |
| Revocation | The peer authenticates with its pinned key and declines the pairing | Read the per-peer handshake outcome after reconnect. A discovery probe alone cannot assess pairing. | 对方已取消配对，如需继续同步请重新配对。 |

## Gaps and proposed fixes

- Verify Windows Public and Private profiles, guest isolation, VPN routes, real address changes, and actual sleep/wake with the two-host probe. A local LAN-IP probe can establish that the bind works. The remote probe measures inbound access.
- Legacy implementations send an unauthenticated unknown-peer message. Retain the local pin and data when receiving it. Upgrade both peers for authenticated offline revocation. A failed storage cleanup remains pending on disk for restart or explicit cleanup.
- An interrupted final pairing confirmation can leave a pin on one side. Reissuing a code recovers. To remove the manual step, add idempotent confirmation across reconnects.
- A named manual address recovers when name resolution changes. For a numeric address on a multicast-blocked network, ask for the new address. An OS network-change signal could prompt a bounded reconnect without idle polling.
- A bit-for-bit copied key and ID are cryptographically identical. Add an explicit device-identity reset for migrations and optionally surface competing authenticated endpoints as a diagnostic hint.
- Give identity mismatches their own desktop pairing message so users can distinguish a copied identity from an unreachable address.
- The wire handshake does not report the remote SQLite failure to the sender. Add a negotiated authenticated retry reason for store failures to show equivalent diagnostics on both devices.
- Frames are bounded to 16 MiB and 180 seconds. Very slow links or larger snapshots may need a protocol revision with independently acknowledged chunks.
