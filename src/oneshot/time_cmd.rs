//! `time` — the camera's clock and time zone, as the camera holds them.
//!
//! `set-time` writes the clock and reports what it wrote; nothing in the CLI
//! before this command told you what the camera *thinks* the time is. That is the
//! reading you need when a camera's recordings carry the wrong timestamps, and it
//! is the only way to see a clock that was never set: firmware boots to a factory
//! date (1999 or 2000), and the core returns `None` for anything before 2019 so a
//! factory date is never mistaken for a real reading. This command says so out
//! loud instead of printing an epoch.
//!
//! The block is read through `get_general` (`<SystemGeneral>`), the same carrier
//! `set-time` writes, so the time zone printed here is the base offset the camera
//! stores — before its own DST rule is applied on screen. `<Dst><enable>` and
//! `<Dst><offset>` (the `dst` family of `settings`) are what make the displayed
//! time differ from this one; `<isDst>` shows whether DST is in effect right now.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::Outcome;

/// Reads `<SystemGeneral>` and the derived clock.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let general = cam
		.get_general()
		.await
		.context("SystemGeneral read (cmd 104) failed")?;
	let clock = cam.get_time().await.context("camera clock read failed")?;
	Ok(Outcome::Clock {
		utc: clock.map(|t| {
			t.format(&time::format_description::well_known::Rfc3339)
				.unwrap_or_else(|_| t.to_string())
		}),
		time_zone: general.time_zone,
		osd_format: general.osd_format,
		time_format: general.time_format,
		language: general.language,
		device_name: general.device_name,
		is_dst: general.is_dst,
	})
}

/// Trait-object route: `get_general` / `get_time` live on the concrete
/// `BcCamera` and pointedly not on `CameraDriver`, so the real body is
/// dispatched from `run_support` before this seam. Reaching this arm means that
/// branch was skipped (same convention as `audio_settings::run_via_driver`).
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("time requires a concrete BcCamera; not supported through CameraDriver")
}

/// The camera's `<timeZone>` offset in seconds, spelled the way a human reads a
/// zone. The camera uses the POSIX sign convention (UTC+1 is printed `-3600`), so
/// the sign is **flipped** here to say "UTC+1" — the convention is documented on
/// the field, and inverting it is what makes the printed zone match the wall
/// clock. `None` when the camera printed no offset.
pub fn offset_label(seconds: Option<i32>) -> String {
	let Some(raw) = seconds else {
		return "(not printed)".to_string();
	};
	let east = -raw;
	let sign = if east < 0 { '-' } else { '+' };
	let east = east.abs();
	let (h, m) = (east / 3600, (east % 3600) / 60);
	if m == 0 {
		format!("UTC{sign}{h}")
	} else {
		format!("UTC{sign}{h}:{m:02}")
	}
}

#[cfg(test)]
mod tests {
	use super::offset_label;

	/// The camera stores a POSIX `TZ` offset, whose sign is inverted relative to
	/// the way a person reads a time zone: `-3600` is the wall clock an hour
	/// *east* of Greenwich. Printing the stored sign would put every European
	/// camera on the wrong side of Greenwich.
	#[test]
	fn the_posix_sign_is_inverted_for_reading() {
		assert_eq!(offset_label(Some(-3600)), "UTC+1");
		assert_eq!(offset_label(Some(3600)), "UTC-1");
		assert_eq!(offset_label(Some(0)), "UTC+0");
	}

	/// Half-hour and three-quarter-hour zones exist (UTC+5:30, UTC+8:45,
	/// UTC-3:30). Truncating the minutes to zero would silently move those
	/// cameras by up to forty-five minutes, which is the bug the minutes field
	/// is there to prevent.
	#[test]
	fn minutes_survive() {
		assert_eq!(offset_label(Some(-19800)), "UTC+5:30");
		assert_eq!(offset_label(Some(12600)), "UTC-3:30");
		assert_eq!(offset_label(Some(-31500)), "UTC+8:45");
	}

	/// A camera that did not print `timeZone` gets a stated absence, not a
	/// plausible-looking UTC+0.
	#[test]
	fn an_absent_zone_is_not_called_utc() {
		assert_eq!(offset_label(None), "(not printed)");
	}
}
