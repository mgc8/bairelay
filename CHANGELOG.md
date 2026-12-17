# Changelog

## [Unreleased] — post-1.3.0 field fixes (2026-12-12/13)

Deployed against the Reolink Video Doorbell (D340B class) under Home
Assistant after a week of field diagnosis. All changes are on
`two-way-audio-and-settings`; The push 252 path and the battery leaves gain card fields; the JSON
`battery` object and the `status/battery` XML serialisation now omit absent
tags rather than fabricating zeros (see the Fixed section), which is a
format change for consumers — the `battery` leaves clear instead of
reading 0. A new topic `status/sleep_verdict` carries the on-demand sleep
probe verdict; the teardown probe stays log-only.

### Fixed
- **Battery telemetry was frozen.** The bridge only ever polled frame 253,
  which times out on this firmware; the camera-initiated `BatteryInfoList`
  (252) push was received and dropped. The push is now wired
  (`BcCamera::on_battery_info_list` + a per-session `battery_push_listener`)
  and published to the existing topics (`status/battery_level` retained and
  the `battery` family leaves), rate-limited to one publish per 60 s or on
  change. The official app reads the same push; the bridge now agrees with it.
- **No more phantom zeros.** `BatteryInfo` fields are `Option<T>`: a frame
  whose tags are absent no longer publishes 0 mV / 0 °C / 0 % as if they were
  measurements. Absent fields clear the leaf instead.
- **The "no battery" latch no longer latches forever.** Three consecutive
  refusals used to disable battery polling for the whole process lifetime;
  it now re-arms after 24 h, keeping the anti-spam behaviour.
- **Battery poll failures were invisible.** They logged at debug in a
deployment that runs at info. Now warn, throttled to one per five minutes.

### Changed
- **Keepalive recalibrated to the protocol consensus** (reolink-cli, nodelink,
  reolink_aio all ping at 30 s): ping cadence 5 s → 30 s, failure threshold
  5 → 3. A dead session is now detected in ~90 s instead of ~25 s — the
  deliberate trade for a radio the camera is allowed to sleep between probes
  (the "perpetual cycle" trap). `probe_session_secs` stays configurable.
- **The camera-initiated heartbeat (frame 234) answer is verified on the
  connection channel** by a dedicated test; the answer contract (200, class
  0x6414, empty body, session channel) is documented in the handler.

### Added
- **Sleep probe at session teardown**: a bounded frame-253 probe (700 ms
  timeout, sleep only after 3 consecutive timeouts) runs before the logout,
  logging a derived verdict. Never a free-running ticker.
- **Sleep probe on demand**: `query/sleep` runs the hysteresis loop
  (capped at 5 probes) and publishes the verdict retained on the new
  `status/sleep` topic (`awake` / `sleep` / `uncertain`). Tested in
  production: `query/sleep` → `status/sleep=awake`.
- **Documented invariants** in the wake-server and teardown paths: the bridge
  cannot wake a sleeping camera on demand (it detects wake via the register
  port), logout precedes every close, and the D2C_DISC cooldown gap is noted.

### Fixed after the audit (same branch)

- **Battery push handler installed before login**: a firmware that puts its
  `BatteryInfoList` (252) in the login exchange now has its handler in place;
  installing after `get_support()` missed that first push.
- **`on_battery_info_list` contract**: a second installation on the same
  connection is rejected (`SimultaneousSubscriptionId`) — the doc said it
  replaced the previous handler. One install site: `try_connect` before login.
- **Push throttle race**: the publish decision and its record happen under a
  single mutex (was check-then-act across two lock scopes).
- **`CameraLoginBusy` (login response 400 = device occupied / prior session
  alive)**: transient — retried with the reconnect backoff; 401 is now the
  terminal `AuthFailed` credential verdict. Previously a busy camera caused
  permanent retry stop.
- **Sleep probe tri-state**: a transport error (non-refusal `Ok(Err(_))`)
  keeps the streak and leaves `uncertain` — so `uncertain` and the 5-probe
  ceiling are reachable, and the probe no longer declares awake on arbitrary
  transport errors.
- **`status/sleep` renamed to `status/sleep_verdict`**: the former collided
  with the `sleep` settings family parent topic (`status/sleep/state`). The
  verdict is now cached and replayed on broker reconnect.
- **Press window kept at 30 s**: the 180 s change re-admitted the 119 s
  end-of-session ghost the bound exists to refuse; the regression test is
  back to `duration=Some(119449)` and refuses it.
- **`<timer><hb>` negotiated in `D2C_C_R`** now sets the outgoing C2D_HB
  cadence (was parsed but unused; default stays 1 s).
- **D2C_HB acknowledged** with a C2D_HB heartbeat when the ids match
  (nodelink `BcUdpStream.ts:2121-2139`; the ack previously logged only).
- **BatteryInfo carries the four SDK/RCLI fields** `powerSupplyStatus`,
  `batteryType`, `lowBatteryThreshold`, `superLowPower` (APK strings
  `[so@0x22db5e]`, `[so@0x24665d]`, `[so@0x245332]`, `[so@0x245346]`).
- **rustfmt/clippy/rustdoc**: `cargo fmt` clean (all 24 hunks), the redundant
  `matches!(_, Err(_))` replaced with `is_err()`, the private-intra-doc link in
  `battery_push_listener` replaced by text; `battery.rs` LF line endings
  restored (was CRLF `\r\r\n`, 261 lines, from an editor conversion).
- **Docs**: `docs/implementation.md` keepalive 5 s → 30 s and failures 5 → 3;
  the duplicated `config.rs` doc line removed.

## [1.3.0] — 2026-12-07

### Added
- Two-way audio: `talk` and `audio-bridge` one-shots (go2rtc backchannel
  plumbing), silence keepalive, talk-capability probe (docs/two-way-audio.md)
- Settings family over MQTT discovery switches for camera and wired chime, with
  refusal-safe published text (docs/settings.md, docs/availability.md)
- Wake-server: permissive `0x31` announcement decoding, doorbell press and
  burst events as HA events (docs/wake-local-addressing.md)
- Per-camera media pacer keys (`video_pacer_latency_ms` / `*_max_lead_ms`
  and audio counterparts)
- Opt-in startup UID discovery (disabled by default) and family-state memory
  with wake-burst budgeting

### Verified on
- Reolink Video Doorbell (battery) D340B class, fw `v3.0.0.4636_25060550`, cloud-disabled,
  paired with a mains Reolink Chime, under Home Assistant

### Changed
- Command names and identifiers in English throughout (`audio-bridge`
  canonical); published text sanitised at the MQTT boundary
- Wake burst: `sleep` and `wifi` now outrank `ntp`, `dst` and `autoreboot` in the
  read order, so the paid wake window spends its eight commands on the families
  whose values move on their own. Measured on camera before the change: the plan
  read `osd, motion, audio, denoise, pir, ntp, dst, autoreboot` and stopped at the
  command bound naming `autoreboot`, while `general, mask, sleep, wifi, image,
  chime` were deferred every time. `ntp`, `dst` and `autoreboot` are near-static
  and are refreshed by the write that changes them, so the previous order paid
  for them twice; the plan now reads `osd, motion, sleep, wifi, audio, denoise,
  pir` and is cut at `general`. The regression test replays the pre-change order
  to prove the measured plan is the one it replaces.

## [1.1.2] — 2026-06-08

Maintenance release:
- Renamed crates to avoid clashing namespaces
- Published to crates.io
- Updated CI to fix code review issues
- Added automattic crates.io publishing

### Changes

- codeql: build-mode none + v4 actions
- ci: explicit workflow permissions + codeql advanced setup
- ci: auto-publish to crates.io on release publish
- bairelay: fix cargo exclude patterns with leading slash
- bairelay-neolink-core: pin env_logger dev-dep for crates.io
- crates: exclude unneeded files.
- crates: update documentation, add publish-crates.sh
- crates: workspace.dependencies, polish, release.sh bump
- rename: bairelay-* namespace for crates.io publishing

## [1.1.1] — 2026-05-15

HAOS App fixes and improvements:
- separate `address` / `uid` / `username` / `idle_disconnect` fields per camera (was a single `host_or_uid` blob).
- `/config/bairelay/config.toml` is now the authoritative editable config — bootstrapped from an annotated template on first start, merged with the form on every restart. The file no longer needs to restate `username` for partial-overrride camera entries.
- `/config/bairelay/effective.toml` written every start (read-only diagnostic of the merged result, with defaults stripped).
- HA MQTT discovery auto-enabled at default topic `homeassistant`; entities appear in HA without manual `[mqtt.discovery]` configuration.
- Configuration form labels and inline descriptions localised via `translations/en.yaml`.
       
### Changes

- release: mirror CHANGELOG section to hassio/bairelay/CHANGELOG.md
- hassio: config.toml authoritative; auto-discovery; UI labels
- hassio: split address/uid/username; add idle_disconnect (default true)
- hassio: pass --mqtt-ssl as flag; silence bashio Service-not-enabled noise
- docs: HA UI is Settings -> Apps -> Install app (renamed in 2026.2)
- tests: ip-monitor-route daemon kills Colima's re-added eth0 route
- release: arm64 case match; build+release skip on release:published
- ci: force rustup default stable after dtolnay; print rustup show
- Updated CHANGELOG.md and fixed release script.
- ci: pin toolchain via rust-toolchain.toml

## [1.1.0] — 2026-05-15

Added Dockerfile and initial Home Assistant Add-On support under `hassio/` then updated documentation accordingly.

### Changes

- hassio: rename map to homeassistant_config; drop default boot:auto
- hassio: set SHELL ash -o pipefail so sha256sum pipe propagates
- ci: pin hadolint-action to v3.3.0
- tests: persistent fix for Colima VM networking (route + DNS)
- hassio: real icon + logo from docs/logos/ source masters
- hassio: pin base image to ghcr.io/hassio-addons/base:20.1.1
- hassio: field-merge MqttServerConfig — preserve base topic_prefix
- docs: README install-as-add-on section + CHANGELOG 1.1.0 entry
- ha-verify: list --bairelay-as-container in --help; drop dead id file
- ci: hadolint + HA add-on YAML lint on every push
- testing: document HA add-on verification surfaces
- ha-verify: --bairelay-as-container runs the add-on image
- release.sh: replay block covers hassio manifest too
- release.sh: bump hassio/bairelay/config.yaml version in lockstep
- release.yml: docker job pushes per-arch images to GHCR on publish
- release.yml: publish SHA256SUMS alongside tarballs
- hassio: boot:auto + entrypoint /tmp comment
- hassio: treat --mqtt-port 0 as unset sentinel
- hassio: CHANGELOG + README stubs for the add-on directory
- hassio: DOCS.md — install, options form, TOML overlay, debug
- hassio: placeholder transparent icon + logo (replace later)
- hassio: s6 longrun service runs render-hassio-config + bairelay
- hassio: Dockerfile pulls SHA-verified tarball from GH release
- hassio: build.yaml pins hassio-addons/base 15.0.10 per arch
- hassio: config.yaml — slug, options, services, network
- hassio: repository.yaml at repo root for HA scanner
- hassio: rustfmt fixup for cmd.rs
- hassio: end-to-end CLI test for render-hassio-config
- hassio: wire render-hassio-config subcommand into CLI
- hassio: tighten merge — pin wake_server.enable, flag mqtt invariant
- hassio: top-level merge() ties top-level + per-camera passes
- hassio: merge_cameras combines HA-options + overlay by name
- hassio: merge_top_level overlays bairelay-wide knobs
- hassio: parse_overlay reads operator TOML
- hassio: pin build_base_config field mappings; cover half-set creds
- hassio: cover empty-camera + no-mqtt-injection + ssl paths
- hassio: build_base_config maps HassioOptions to Config
- hassio: add MqttServiceFlags struct for Supervisor injection
- hassio: parse Supervisor options.json into HassioOptions
- hassio: scaffold module tree for render-hassio-config
- build: target reproducible releases; bump workspace to 1.0.0
- readme: bump stated rust toolchain floor to 1.93

## [1.0.0] — 2026-05-03

First public binary release.

### Changes

- set_time: read DST and compensate, fix +1h drift
- mqtt: cache + republish status on broker ConnAck for HA recovery
- mqtt: title-case preserves caps + splits on `-`; fix Floodlight Tasks

## [0.9.0] — 2026-05-02

Initial repo published.

Bairelay is a pure-Rust replacement for [Neolink](https://github.com/QuantumEntangledAndy/neolink) for Reolink battery cameras (Argus class). Relevant Baichuan-protocol code from Neolink is vendored in `neolink_core`; everything else is a clean rewrite.

### Highlights vs Neolink
- Pure Rust, no GStreamer — single static binary, no native deps.
- Stable jitter-free RTSP / RTSPS with audio + video pacers, gap bridging and proper battery-camera lifecycle.
- Tighter Home Assistant integration via MQTT including image previews with overlays, reading camera presets, PTZ and more.
- HEVC handling that survives Home Assistant's `ffmpeg:` re-publish and go2rtc's snapshot transcoder.
- Local replacements for Reolink's cloud wake server `p2p.reolink.com` and motion-push listener `pushx.reolink.com` (experimental).
- Improved one-shot CLI subcommands and a `check-config` validator with a coarse exit-code table.
- TLS (`rtsps://`) parallel listener with optional client-cert mTLS.
- Drop-in compatible with Neolink configs via `mqtt.topic_prefix = "neolink"`.
- >2000 workspace tests, fuzz harness, live-verify rigs against real Argus hardware.

### Deferred
- Two-way audio (`talk`).

See `README.md` for full rationale and acknowledgements.

