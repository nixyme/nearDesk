# Public delivery regression surface

This change answers first installation, the public download entry and cross-network
use without an overlay. It does not change screen capture, encoding or frame scheduling.
The table records every modified existing source file; validation results are recorded
separately so a successful build cannot be confused with a successful WAN session.

| Existing file | Changed runtime path and necessity |
| --- | --- |
| `libs/hbb_common/src/config.rs` | Built-in rendezvous address/public key. A fresh client must register with the owned server without manual configuration; explicit custom settings still override them. |
| `src/common.rs` | Defaults for UDP punch and WebRTC. The owned, compatible signaling server must no longer inherit the unknown-private-server disablement; explicit user disablement and other custom servers keep their behavior. |
| `src/connection_policy.rs` | Capability allowlist for the owned signaling endpoint, including its normal explicit port. Existing proxy and relay rejection remain intact. |
| `src/rendezvous_mediator.rs` | Incoming direct connection requests. A symmetric NAT label no longer suppresses every bounded punching attempt; privacy intent and disabled TCP remain respected. |
| `src/client.rs` | WAN direct-attempt budget. A one-second symmetric-NAT budget assumed a relay fallback that this product does not have; WAN attempts receive at least four seconds. LAN timeout behavior is retained. |
| `src/auto_update/network.rs` | Object HTTP ranges. Start at 64 KiB and adapt between 16 and 256 KiB so slow public downloads can persist progress within the existing ten-second request bound. Signature/hash/range validation, user cancellation and pacing remain intact. |
| `src/auto_update/network_tests.rs` | Test fixtures now answer the requested adaptive ranges; resume, exact content, ignored/malformed ranges and cancellation are still verified. Adds slow/fast size adaptation checks. |
| `src/platform/windows.rs` | Thin managed-install hooks, service identity pinning, update-task uninstall cleanup and installed release version. Unsigned-baseline legacy installers retain their old setup path; only the NearDesk service receives the formal identity pin. |
| `libs/neardesk-update/src/bin/neardesk-update-host/main.rs` | New `--bootstrap-install` dispatch after native signed-bundle verification. Existing update/recovery commands retain their paths. |
| `libs/neardesk-update/Cargo.toml` | Enables the existing Windows API dependency's system-information feature to resolve the trusted system PowerShell executable. No new dependency. |
| `libs/portable/Cargo.toml` | Public wrapper's product metadata identifies NearDesk. Internal package identity and upstream attribution remain intact. |
| `libs/portable/build.rs` | Wrapper version resources use the release version when supplied; default builds keep existing behavior. |
| `libs/portable/src/ui.rs` | Self-extraction indicator shows the correct product name. The extraction and startup logic is unchanged. |

New installation logic is confined to `src/platform/windows/managed_install.rs` and
`libs/neardesk-update/src/bin/neardesk-update-host/fresh_install.{rs,ps1}`. It admits
only a signed full baseline, refuses overwrite of an already managed installation,
checks protected paths, registers recovery and waits for a sustained healthy startup.

The separately pinned signaling server patch changes only `src/rendezvous_server.rs`
and `libs/hbb_common/protos/rendezvous.proto`, with new direct candidate routing in a
leaf module. The changes restore missing UDP NAT echo, protocol fields and bounded
trickle forwarding. Registration, database/key storage and old one-response requests
retain their existing path. No session relay is added or deployed.

Workspace-level `工具/update-server/nginx-locations.conf` adds isolated public download,
page and stable-update routes. The existing test update feed and WebOTA routes remain.
The other workspace edits are task/progress documentation. Generated blobs, installer
metadata, build logs, signatures and binaries stay in build/output directories.

## Automatic NearDesk availability (1.5.15)

The product no longer exposes its Windows service as a separate user-managed object.
The following additional existing paths are necessary for that change:

| Existing file | Changed runtime path and necessity |
| --- | --- |
| `src/core_main.rs` | Pins the formal executable identity before configuration is opened and initializes automatic availability on ordinary runtime launches. Other executable identities retain environment overrides. |
| `src/common.rs` | Hides the legacy stop-service capability for the formal Windows identity, including the tray. |
| `src/ui_interface.rs` | Formal service options request automatic recovery instead of uninstall/reinstall; loss of IPC requests the existing recovery task, rate limited in the platform module. |
| `src/platform/windows.rs` | Rejects the old formal-service removal/reinstallation entry points and no longer lets a stale stop flag disable installation. Full application uninstall remains available. |
| `src/tray.rs` | The idle formal tooltip identifies NearDesk without claiming network readiness; test/upstream behavior remains. |
| `flutter/lib/desktop/pages/connection_page.dart` | Formal Windows status describes startup, connection readiness or retrying; removes the manual service-start link. |
| `flutter/lib/desktop/pages/desktop_setting_page.dart` | Omits the formal Windows service-management card. |
| `src/lang/*.rs` | Appends exactly three feature keys as required by the localization contract; Chinese translations and English-key fallback, no edits to existing translations. |
| `src/auto_update.rs` and `src/auto_update/host.rs` | The existing service worker refreshes the protected recovery helper from the committed signed release, under its request lease. Without this, upgraded installations would keep the old recovery logic. |
| `libs/neardesk-update/src/bin/neardesk-update-host/main.rs` | Runs availability maintenance before ordinary update work, only for formal NearDesk. |
| `libs/neardesk-update/src/bin/neardesk-update-host/windows.rs` | Adds an opt-in service registration path with automatic startup and bounded crash-restart delays; existing callers retain the original service-open checks. |
| `libs/neardesk-update/src/bin/neardesk-update-host/bootstrap.rs` | Reuses the existing complete inventory verification before restarting a stopped or missing installation. This extraction prevents a second, weaker integrity checker. |
| `AGENTS.md` | Corrects the documented precedence for the formal executable identity. |

New platform lifecycle state is confined to `src/platform/windows/lifecycle.rs`.
Recovery orchestration is confined to the updater's new `lifecycle.rs`; it uses the
existing privileged recovery task and request lock. It neither adds a resident watchdog
nor relaxes session authentication. A pending/interrupted update keeps its existing
transaction path. Fresh installation adds a logon trigger to the existing task.

Final audit (2026-10-11): all 54 modified language files append only the three new status keys. No capture, encoder, video queue, or FPS path changed. The target-only bootstrap branch retains its original `checked_path` checks; restoring these checks was a post-release source fix, tested with a valid empty target and a rejected junction target, and is not in published seq17. Exact deployed and unshipped boundaries are recorded in `validation-1.5.15.json`.

## Public UDP candidate discovery (1.5.16 candidate)

Same-socket measurements on the current networks found a stable local public mapping
across four independent STUN destinations, but destination-dependent ports on PC9950.
An independent bounded port search then exchanged packets in both directions without
an overlay: the peer's signaled port was 22772 and its actual source port was 22967.
This establishes a viable UDP path, not an authenticated desktop session.

The new `src/common/udp_candidates.rs` owns the bounded discovery state machine. Each
side searches at most 2049 ports near the observed mapping, only on the signaled IPv4
address, before a 14-second deadline. Controller and listener search in successive
windows so they do not continually change both destination-dependent mappings. A
random challenge proves reachability; the existing encrypted identity/login handshake
still decides authentication. Delayed NAT responses and unsolicited data are ignored;
the listener retains the first KCP packet while handing over the connected socket.

| Existing file | Changed runtime path and necessity |
| --- | --- |
| `src/common.rs` | Declares the feature module beside the existing punch packet format; the established fixed-endpoint punch implementation is unchanged. |
| `src/client.rs` | Public IPv4 UDP candidates remain unconnected until discovery validates the actual peer port; otherwise the kernel discards remapped peer packets. A dedicated UDP connector then starts the existing KCP and authenticated session path. LAN and IPv6 retain their current connectors. |
| `src/rendezvous_mediator.rs` | Public IPv4 UDP listeners use the same discovery module and preserve the first KCP packet. Private/overlay addresses and IPv6 retain the existing connected punch path. |

UDP-disabled paths never create this attempt. No signaling schema, capture, codec,
frame queue or dependency changes are required. The fixed-port nearLink transport is
unchanged; success of the separate UDP/KCP path must not be labeled nearLink transport.
The target preflight validation fix documented above is also included in the candidate
helper. Deployment and actual desktop acceptance remain separate from build success.

## Public UDP reconnect follow-up (1.5.17 candidate)

The same three existing integration files above remain the only added integration
surface. In `src/rendezvous_mediator.rs`, preferred nearLink acceptance now runs beside
other direct listeners instead of delaying their signaling answer by up to four
seconds. NearLink-only still awaits only that transport; disabled mode follows the
existing path. Session identity checks and login permission remain unchanged.

The feature module now covers up to 4097 candidate ports within the existing 14-second
deadline. A fixed Tokio interval skips missed ticks, avoiding accumulated Windows timer
rounding without a catch-up burst. ICMP connection reset/refused errors from closed
candidate ports no longer impose an extra sleep; other receive errors fail the attempt.
The port search still targets only the signaled public IPv4 address. This is a bounded
strategy, not a guarantee for every NAT. Windows behavior tests include a remapping
1500 ports away and a lost ACK. Actual repeated connection and desktop acceptance
remain separate from these tests.

## KCP receiver-paced video (1.5.18 candidate)

A real public UDP/KCP desktop session succeeded on 1.5.17, but the user observed
about eight seconds of lag. KCP's `poll_flush` returns immediately after enqueueing
into a 128-message channel; the existing producer notification therefore measures
queue admission rather than remote delivery. The compatible protocol already has
`LoginRequest.video_ack_required` and `Misc.VideoReceived` for receiver pacing.

- `src/client.rs`: one per-connection flag is included in the existing login request.
- `src/client/io_loop.rs`: reset that flag after every successful connection, enable
  it only for KCP desktop/camera sessions, and acknowledge a complete received video
  message after handing it to the decoder queue. A failed acknowledgement closes
  the failed session rather than letting the sender wait silently.

The server's existing acknowledgement path now controls capture pacing for those
sessions. TCP, WebRTC, nearLink, file transfer and forwarding retain their previous
login/receive paths. There is no protobuf or KCP dependency change, no authentication
change, and no frame-reference data is removed from the ordered transport.

### 1.5.19 Windows KCP receive burst buffering

- `src/kcp_stream.rs`: two Windows-only setup calls before connect/accept. No change to framing, retransmission, congestion mode, send windows, or non-Windows paths.
- `src/kcp_stream/socket_buffer.rs`: increase a smaller UDP receive buffer to 2 MiB so the existing 1024 × 1200-byte KCP flush fits before the reader resumes. No send-buffer enlargement; failed option calls log a warning and retain the existing path.
- Existing TCP/WebRTC/nearLink and capture/encoder paths are unchanged by 1.5.19. Receiver confirmation from 1.5.18 remains enabled only for KCP video.
- Baseline Windows loopback: 512 KiB framed payload, 12 samples per case. Default buffer/turbo 33–107 ms; 2 MiB/turbo 6–48 ms. Congestion-control variant 400–1690 ms, so it is not enabled by this fix. These are local burst tests, not WAN latency claims.

### 1.5.20 bounded candidate revisit

- `src/common/udp_candidates.rs` only: the controller revisits the same 4097 candidate ports once during the listener search window. The first fixed-listener phase, source-IP admission, challenge validation, KCP first-packet preservation, authentication and 14-second deadline remain. Maximum candidate sends rise from one pass to two for the controller; the listener still makes one pass.
- New Windows UDP behavior case: the peer discards probes for six seconds before opening its return filter. Original implementation times out; the revised implementation and the other four candidate tests pass. This proves recovery from that timing condition, not the current carrier NAT's exact internal policy or a public success rate.

- Final KCP setup path rechecked with the 512 KiB frame benchmark: default-created sockets now take 6–8 ms after a 41 ms first frame (12 samples); the explicit 2 MiB control is comparable. This remains a Windows loopback measurement, not a WAN claim. Evidence: `target/kcp-latency-20261011/post-fix-bench.log`.

## Bounded native video pipeline (1.5.21 candidate)

Same-host timestamps on 1.5.20 show capture-call P50 9 ms and encoding P50 19 ms,
but 70 ms from send admission to the next capture start. A single outstanding
receipt serializes capture/encode behind each network round trip.

- `src/server/connection.rs`: only native Windows sessions requesting video receipts
  receive a two-message admission window. The Windows client currently requests it
  only for KCP desktop/camera. Login initializes the window before authorization;
  each sent video message records its display, and an ordered receipt releases one
  entry. The next capture may begin while one message is still awaiting receipt.
  The video select arm stops at two; the other-message arm must regard blocked video
  as unavailable or its fairness preference could starve control traffic. Discarded
  unsent frames release capture without creating receipt credit, preserving keyframe
  recovery. These hooks are necessary at the existing admission/acknowledgement points.
- New `src/server/connection/video_receipts.rs`: bounded FIFO and behavior tests for
  delayed/extra receipts and multi-display wire order. No new protocol or dependencies.

Web receipt behavior and non-receipt transports use their old paths. The frame count
bound supplements the existing queued-byte and prediction-reference recovery rules;
it is not a claim that two arbitrarily large frames imply a particular latency.

## Decoder startup receipt pacing (1.5.22 candidate)

The 1.5.21 trace records ten arrivals during a 158-ms first decode, followed by a
host `switch to refresh`. The unchanged live queue expires frames at 100 ms, so
acknowledging all of those arrivals defeats the two-frame host bound during decoder
initialization. A replay against the production queue reproduces the reference loss.

- `src/client.rs`: declares the new receipt module and gives the existing single video
  worker entry point an optional startup signal. An attempt guard finishes on success,
  decoder error or early fallback, so a needed replacement keyframe is not
  blocked behind a receipt that waits for successful pixels.
- `src/client/io_loop.rs`: only receipt-enabled KCP desktop/camera sessions construct
  startup state. Their receipts remain in wire order until the relevant decoder's
  initial attempt finishes. The existing `VideoQueueReady` control channel wakes the
  receive loop; no network read waits on decoder initialization. Closing a video
  worker or discarding its pending frames for refresh releases its startup signal.
  Each worker owns a distinct signal, so completion
  from a replaced worker cannot release the new worker's receipts.
- New `src/client/video_receipts.rs`: one-shot decoder completion, ordered deferred
  receipts, a metadata bound for peers ignoring pacing, and focused behavior tests.

The live queue's age/byte/reference rules are unchanged. Initialized KCP decoders
continue acknowledging arrivals. Other transports do not construct the optional
startup state. No wire schema, new Data variant, dependencies, capture or codec
settings change. The private worker signature has exactly one in-scope caller;
there are no unrelated callers with placeholder arguments.

## Sustained clean recovery (1.5.23 candidate)

- `src/server/video_qos/latency_guard/jitter.rs` only: the quality-first latency guard requires 15 seconds of continuous clean feedback as well as the existing minimum reply count before each 5% upward quality probe. Non-clean, severe or stale feedback resets the clean interval. A few quick replies after backlog drains no longer trigger immediate upward probing. Fast downward pressure thresholds, their cooldown, and quality floors retain their prior behavior.
- One optional timestamp lives inside the existing per-viewer jitter guard. No shared signatures, dependencies, frame caps, FPS display semantics, codec/capture settings, protocol or other transport paths change. Legacy QoS does not enter this guard. Slower quality restoration after congestion is intentional and is the tradeoff for fewer repeated queue spikes; this does not promise stable performance on a physically variable link.
- Validation: production QoS module snapshot hash-bound to source, 127 passed / 0 failed / 3 existing ignored. Two new recovery tests fail against the previous implementation. Identical sustained-motion fluid queue comparison reduces delayed seconds from 48/45/51 to 12/9/18 across three capacities; it is not a device or WAN benchmark. Full release build and two-host installed inventory are separate gates.


## 1.5.24: one installation and in-place setup (2026-10-12)

User requirement: retire old versions automatically during setup and prevent a second product/main window. This supersedes the previous practice of retaining NearDeskTest beside the formal installation. Necessary service, capture, tray and connection-manager processes remain part of one installed version.

| Existing file | Existing runtime path changed | Why required |
| --- | --- | --- |
| src/core_main.rs | Windows startup before global initialization | Thin hook redirects ordinary copied executables before they start another backend. |
| src/platform/windows/lifecycle.rs | Formal NearDesk ordinary launch | Routes a copied executable to the canonical managed installation; installer, service and other special roles keep their paths. |
| src/platform/windows.rs | Windows installer dispatch | Existing managed installations enter the recoverable upgrade transaction before legacy uninstall/copy logic. |
| src/platform/windows/managed_install.rs | Signed public bundle installation | Enforces one canonical root; copies only signed inventory into protected staging and verifies it with the installed helper before execution. |
| flutter/windows/runner/main.cpp | Formal main-window creation | Atomic ownership closes the FindWindow creation race; install and connection-manager roles remain exempt. |
| libs/neardesk-update/src/bin/neardesk-update-host/main.rs | Host installer and successful recovery | Adds installer commands and thin reconciliation hooks after committed startup. |
| libs/neardesk-update/src/bin/neardesk-update-host/lifecycle.rs | Healthy formal installation maintenance | Reconciles once per committed release and retries a busy legacy cleanup. |

New logic is confined to single_instance.h and the updater's install_update.rs, installation.rs and installation.ps1. No shared protocol, transport, codec, trait, dependency or UI translation changes were needed. A committed signed baseline is verified for installed integrity without imposing download expiry on it. Reconciliation owns the request lease; replacement still requires the activity gate and sustained startup health.

Evidence: target/single-install-1524-20261012. Updater tests: 42 passed, 1 subprocess helper ignored. Wrapper tests: 9 passed. Actual 24-process main-instance stress test: one owner and 23 rejected; worker exemption passed. Tampered signature and older signed 1.5.15 refused; identical 1.5.23 reinstall succeeded without interruption. Both hosts' NearDeskTest 1.5.11 processes, service, recovery task and directory were removed; formal 1.5.23 remained running and registration matched it. Full 1.5.24 replacement is pending release of the active remote-session lease; it is not yet claimed installed. Windows UI automation is unavailable because the computer-use helper reports app-server path missing (os error 3).

The complete offline wrapper was also invoked once. Its elevated step returned exit 1 and it retained 1.5.23 without queuing an update. The handoff removes temporary scripts and does not retain elevated stdout, so that attempt alone does not prove its last reached stage. Separately invoking the verified staged helper and checking activity.lock confirmed an active-session sharing violation (Win32 32). The actual 1.5.24 replacement and subsequent startup remain pending. The candidate installer and its SHA256 were copied to the workspace dist directory with byte equality checks; stable publication remains unchanged.


## 1.5.25: installer uses the existing SYSTEM recovery task

The full 1.5.24 installer reached host replacement after disconnection, then failed startup confirmation: an elevated user could query the service process but CreateToolhelp32Snapshot for its loaded modules returned Win32 5. The transaction rolled back to 1.5.23 and quarantined the failed candidate. The offline installer must execute the same health protocol as the existing SYSTEM updater.

Only the new feature module libs/neardesk-update/src/bin/neardesk-update-host/install_update.rs changes in this follow-up. It queues the signed transaction, triggers the existing protected recovery task, and waits for both request consumption and release of the updater request lease before reconciling metadata or reporting success. The existing updater, health protocol, task registration, process security and rollback implementation remain in place. A regression test holds the recovery lease after request removal and checks that installation cannot report completion prematurely.

## 1.5.26: native COPY source paths

The 1.5.25 transaction succeeded via its verified payload, but the full installer failed before staging finished. Capturing its generated BAT reproduced a failure on the first quoted source path, which mixed native backslashes with the signed inventory's forward slashes. Replaying the same BAT with only source separators normalized copied and verified all 96 files and completed the identical-version installation successfully. src/platform/windows/managed_install.rs now normalizes the COPY source argument at the Windows command boundary; signed inventory paths and filesystem APIs retain their existing meaning. No transport, codec, service health or update transaction behavior changes in this follow-up.

Final acceptance (1.5.26, sequence 29): both DESKTOP-TAO and PC9950 upgraded through the complete offline installer and confirmed all 96 signed files, committed version, matching uninstall registration, automatic service startup, current independent recovery helper and preserved identity/password fields. No legacy NearDeskTest installation or live process remained. Identical-version full-wrapper reinstall also passed. Updater tests: 43 passed (same updater sources as final 1.5.25); current wrapper tests: 9 passed. The unchanged production single-instance header previously passed a 24-process contention test with one owner. UI click behavior was not automated. See validation-1.5.26.json for hashes and per-host evidence.


## 1.5.27 — WebRTC video receipt pacing (2026-10-12)

Problem: the current 1.5.26 desktop session selected WebRTC. The user reported sustained 670 ms latency alongside a 60 FPS capacity estimate. Host logs recorded a 634 ms probe round trip, earlier 5–7 second pending probes, and repeated encoder initialization. This is session probe latency including stream queuing, not measured input-to-display delay. Both endpoints were verified to run only the canonical 1.5.26 installation.

Runtime changes relative to validated 1.5.26:

- `src/client/io_loop.rs`: one negotiation hook also requests existing video receipts for WebRTC desktop/camera connections. A buffered transport write does not prove application receipt. TCP, file transfer, forwarding, RDP and terminal retain their previous selection; KCP retains receipt pacing.
- `src/client/video_receipts.rs`: the local transport/session predicate and its boundary test. Existing decoder-startup deferral and receipt ordering are reused unchanged.
- `src/server/connection.rs` and `src/server/connection/video_receipts.rs`: comments now name WebRTC as well as KCP; executable host behavior is unchanged. Native Windows viewers use the existing two-message window; other native platforms use the existing host receipt mechanism once negotiated.
- `src/server/video_sender_tests.rs`: a real local WebRTC pair demonstrates that two completed writes can precede either application read, the receipt window denies a third picture, incoming key-up remains readable, and one application receipt releases exactly one admission. No production sender algorithm changed.

Minimization: five existing files touched; only the first two change runtime behavior. No codec, bitrate controller, frame-dropping rule, network preference, installer implementation or displayed-number formula changed.

Validation: current full-source native `cargo test --locked --offline --release --lib --features hwcodec,vram,flutter --no-run` succeeded. Selected receipt, sender, video-queue and capacity groups completed 61 test executions, zero failures (three receipt-window tests are also included through the sender module). The new regression uses a real WebRTC loopback connection; it does not establish WAN latency. Earlier isolated harness attempts were discarded because historical dependency caches were incompatible; only the successful current-source native binary is acceptance evidence.

Evidence: `target/latency-1526-20261012/` holds diagnosis and raw native test logs. `target/webrtc-receipts-1527-20261012/test-validation.json` binds the test executable and unchanged 1,397-input source fingerprint before/after testing. Build and installation results follow below; stable latency and frame-rate acceptance remains open.

1.5.27 deployment: both DESKTOP-TAO and PC9950 completed the full offline installer, verified all 96 signed files, committed version, automatic startup, independent recovery helper and retained identity/password configuration. The source fingerprint is `def94c44912274393cc1a6de18130f9af365b562297baa2aaf94502dca3465af`; the installer SHA256 is `451ab0f02175b858829817b5c575dce49ca8752ccd76caa6546a2b0418c17d5a`. The public stable feed and download page remain unchanged.

The user reports latency decreased from hundreds to tens of milliseconds, with lower FPS and remaining perceptible delay. This reconnect selected public IPv4 UDP/KCP rather than the prior WebRTC session, so the live improvement cannot be attributed solely to the WebRTC receipt change. Stable high-frame-rate acceptance is not complete. Existing two-message admission may constrain throughput at higher RTT; no window-size change has been made without paired rate/latency evidence.

## 1.5.28 — Exclude Tailscale host candidates from Direct ICE (2026-10-12)

The slow 1.5.27 reconnect used WebRTC over Tailscale ULA addresses, proven by PID-scoped Windows Kernel Network ETW (1,030 events in 12 seconds). Frame arrival-to-UI-submission was approximately 12–14 ms while arrivals were sparse. This identifies the selected overlay path; it does not identify a DERP server or prove all remaining UDP jitter has the same cause. Temporary transport composition restored public IPv4 UDP, then the temporary file was removed.

Runtime surface relative to validated 1.5.27:

- `libs/hbb_common/src/webrtc/ice_policy.rs`: Direct-only interface admission excludes Tailscale adapters recognized by name or their fd7a:115c:a1e0::/48 allocation, including IPv4 addresses on the same adapter. Remote SDP/trickle candidates in that IPv6 allocation are excluded before connectivity checks. Ordinary CGNAT 100.64/10 and other ULA ranges remain admissible; All/Relay retain previous behavior. The existing WebRTC network enumeration is reused, with no new dependency or OS/VPN configuration changes. Adapter identification does not claim to detect every VPN or an IPv4-only GUID-named overlay.
- `libs/hbb_common/src/webrtc.rs`: one construction hook applies the Direct interface policy. The existing post-connect address-family check logs the actual selected pair to expose future route mistakes. Codec, frame scheduling, acknowledgement window and connection racing are unchanged.
- `src/flutter.rs`: an optional `neardesk::quality` debug log records the exact quality updates sent to Flutter (actual FPS, capacity FPS, idle age, session probe delay and data rate). Enabled only by the diagnostic process log filter; normal release log level leaves the hook off. Delay updates are asynchronous and partial, so analysis must retain their timestamp instead of inventing same-instant measurements.

Minimization: three existing files changed. These hooks are necessary for route exclusion, verification of the selected route, and autonomous collection of the UI readings requested by the user. No UI number formula or networking dependency was altered. Tests and native build/deployment evidence are recorded under `target/direct-ice-1528-20261012/`; WAN stability acceptance is still pending.

### 1.5.28 live finding and 1.5.29 correction

Live logs exposed an empty interface name on both Windows hosts. The dependency merges addresses by name; therefore the 1.5.28 name-based exclusion also removed physical host candidates. Public UDP remained usable, but this candidate restriction is unacceptable. 1.5.28 is an intermediate candidate, not a stable release; it is superseded by the address-level correction.

Final additional runtime surface in 1.5.29:

- `libs/hbb_common/src/webrtc/ice_policy.rs`: returns individual local addresses to exclude. Direct on Windows uses native adapter boundaries; other platforms retain address extraction from identified adapters. All/Relay return no exclusions. Remote SDP/trickle Tailscale IPv6 filtering is unchanged.
- New `libs/hbb_common/src/webrtc/ice_policy/windows.rs`: calls GetAdaptersAddresses with aligned, bounded buffers and identifies Tailscale using adapter name/description or its IPv6 allocation. Addresses on other adapters, including ordinary 100.64/10 carrier addresses, remain available even when WebRTC reports empty names. Native errors are logged and do not erase other candidates.
- `libs/hbb_common/src/webrtc.rs`: feeds the exclusions into the existing per-address filter; no interface-name filter or replacement network snapshot remains.
- `libs/hbb_common/Cargo.toml` and `Cargo.lock`: an optional Windows-only direct dependency on winapi 0.3.9, already present in the locked graph, enabled by the existing WebRTC feature. This reuses the platform bindings instead of handwritten ABI declarations or changing dependency internals. Feature-off has no new runtime path.
- The optional UI quality log in `src/flutter.rs` is unchanged from 1.5.28.

Final surface relative to 1.5.27: five existing files (including the Flutter log hook, manifest and lockfile) and one new Windows module. No capture, encoder, receipt-window size, FPS formula, congestion controller or installer code changed. Native enumeration regression includes the actual Windows host and a synthetic unnamed carrier adapter beside a Tailscale adapter. Stable WAN motion acceptance still requires an authenticated video session.

1.5.29 verification: current-source native Windows ICE/WebRTC tests 37 passed (including native adapter enumeration), complete Rust DLL and Flutter release builds passed, offline installer wrapper tests 9 passed. The 1,398-input source fingerprint before tests/build and after packaging is `c85ff243534300c664b3d314bd1eedba51d17089a65bccb4616dd66525aa36cf`. Installer SHA256: `1c8a1c7aea5cec6016f9653e74f704a929cdf4b864b7034813e45027a0a217f9`. These checks establish implementation and package integrity; they do not establish WAN frame-rate stability.

Final deployment: both hosts verified all 96 signed files of 1.5.29, automatic startup, recovery helper, one canonical installed version and preserved identity settings. Both live logs now exclude exactly their Tailscale adapter addresses. The client established public IPv4 UDP to 116.147.105.154:22254 at 20:52:52 +08:00. As of 20:53:24, no authorized video had arrived; FPS and motion latency remain unmeasured. No stable-performance claim or public stable-feed update has been made.


## 1.5.30 — Receiver progress governs buffered video receipts (2026-10-13)

A Windows viewer using the latest supplied download (expected 1.5.29; its binary has not been inspected) connected to DESKTOP-TAO at 3840x2160 and reported persistent Measuring with uneven motion. Host logs show 1,748 capture/encoder restarts (median interval 380 ms) and HEVC 4:4:4 encoding. The viewer log is unavailable, so the exact origin of those refresh requests remains unobserved. Repeated restart clears the capacity window; this evidence does not measure WAN input-to-display latency.

Runtime surface: src/client/video_receipts.rs now defers receipts until decoder startup has finished and that display has no queued pictures. Dequeue admits overlap with the current decode without acknowledging further arrivals during slow decoding. Weak queue references preserve receipt wire order without retaining removed displays. Refresh and close wake the receipt loop even after startup has finished; src/client/io_loop.rs performs those wakes after queue discard/close. The same login negotiation now includes Nearlink, whose writes also complete on buffered acceptance. Host receipt-window size remains two; capacity semantics, codecs, quality settings and connection racing are unchanged.

Only the two client files change runtime behavior. The two host receipt comments name the additional transport. src/server/video_sender_tests.rs reuses the real buffered-transport receipt/control-input check for a Nearlink loopback pair. Six new receiver regressions cover sustained slow consumption, reset, discarded references, removed displays, global order and post-startup discard/close wakeups. Five queue-progress regressions failed with the original logic (six existing tests passed); final-source validation and candidate packaging are recorded below when completed.

The sender module comment is also corrected: Nearlink start completes on buffered acceptance and has no later Event::Sent. The initial new Nearlink test incorrectly waited for such an event and timed out; the test now handles synchronous acceptance and deferred WebRTC completion separately before checking receipt credit and incoming input. No sender runtime algorithm changed.

Final-source video validation: 68 test executions passed, zero failures (65 unique tests; the three host receipt tests are also included by the sender module). This includes real WebRTC and Nearlink pairs, control-input delivery while video receipt credit is closed, slow-decoder pacing, discard/close wakeups, queue recovery and the unchanged capacity estimator. Source fingerprint before/after tests is 4e06bda9c4f5eb644c74184f35cc59eda96364751d37c4b9279c3410a580751f across 1,400 enumerated inputs. The enumerator includes two generated portable-package inputs; packaging will replace those outputs and record their delta separately from the native-source identity.

1.5.30 candidate delivery: Rust DLL and Flutter Windows release builds passed; all 9 installer-wrapper unit tests passed. DESKTOP-TAO completed the full offline installer, verified all 96 signed files, automatic startup, recovery helper and preserved identity/password configuration; no legacy NearDesk version remains active. The public named installer was fully downloaded over certificate-verified HTTPS and matched SHA256 e5dde6e2568a042de0a2aa0da7f41cdebc9b9916c0b00f54a9107ac084614f06. The public stable feed remains unchanged. The new external viewer has not yet reconnected with 1.5.30, so no post-fix WAN FPS/latency claim is made. See validation-1.5.30.json.

## 2026-10-15 — 默认空闲自动安装

- src/auto_update.rs：既有单写入者在本地同步/下载结束后尝试自动生效；关闭、活动、已安装、请求待完成、隔离及手动回退保留均不发起自动安装。下载锁释放后再排队，接受请求后暂停新清单下载，避免替换其候选。手动操作沿用既有事务。
- src/auto_update/host.rs 与 helper main.rs：失败回执绑定摘要，避免同一失败发布反复重启；已有结果兼容读取，安装/健康/恢复机制不变。
- libs/neardesk-update/src/store.rs、tests.rs：持久保存主动回退保留序号；自动候选限定写入者、开关、新完整发布及未隔离状态，手动再次更新仍可用。
- flutter/lib/desktop/widgets/automatic_updates.dart、src/lang/*.rs：开关明确包含安装，显示等待空闲，新增 key 按语言表规则登记；不改既有翻译。
- libs/neardesk-update/README.md：同步上述运行语义。无图传/网络路径新增改动。测试和完整安装证据待本轮完成后追加。

本轮验证：更新核心 43 项、helper 3 项、HTTP 客户端 6 项、发布 17 项、包装器 9 项通过；Dart 定向分析通过。实机 1.5.31 → 1.5.32 无点击自动安装通过，活动守卫持有时不安装，释放后约 16.23 秒完成；96 文件、运行版本、配置保留通过。详见 docs/diagnostics/2026-10-15-automatic-install/ 与 distribution/validation-1.5.32.json。工具层新增 deliver_windows.py、download-page.html、test_deliver_windows.py 和 verify_automatic_install.py；既有 deploy.py/publish.py 不变。

## 2026-10-16 — 固定短下载页

工作区工具/update-server/nginx-locations.conf 新增 /nd 内部映射到原 HTML 下载页，/nd/ 规范化到 /nd；下载按钮继续随正式发布更新。README.md 记录固定入口，未修改客户端或安装包。服务器配置备份后通过 nginx -t 并平滑重载；公网 HTTPS /nd 返回 200 且与 /neardesk/ 内容一致，HTTP 跳转和尾斜杠规范化通过，1.5.32 安装包 Range 返回 206，公开校验文件与已发布摘要一致，原 WebOTA 首页内容不变。证据：工具/update-server/validation-download-page-20261016.json。
