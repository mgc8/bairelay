# Bairelay HA Add-On — Changelog

## 1.3.0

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

## 1.1.2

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
## 1.1.1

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
## 1.1.0

Initial release. RTSP / MQTT bridge for Reolink battery cameras, packaged as a Home Assistant Add-On. Configuration via the HA options form (identity per camera) + an optional `/config/bairelay/config.toml` overlay for advanced settings.
