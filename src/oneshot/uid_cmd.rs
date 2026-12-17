//! `uid` — the camera's Baichuan identifier (`<Uid>`, cmd 114).
//!
//! The reference client's `info` prints model, firmware and serial, and never this.
//! That is not an oversight: the uid is not a property of the hardware but the
//! address the relay network routes to, which is why bairelay's logs print it through
//! [`bairelay_neolink_core::redact::UidTail`] rather than whole.
//!
//! Asking for it explicitly is a different act from logging it incidentally, and it
//! is worth having: it is the value a config file needs for a cloud-scoped camera,
//! the value `check-config` warns about when discovery would carry it past the local
//! network, and the only way to confirm a camera answers 114 at all. So the whole
//! uid is printed here, at info level and below: nothing in this module writes it to
//! a log line.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::Outcome;

/// Reads `<Uid>` and reports it in full.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let uid = cam
		.get_uid()
		.await
		.context("Uid read (cmd 114): the camera refused or never answered")?;
	Ok(Outcome::Uid {
		uid: uid.uid,
		version: uid.version,
	})
}

/// Trait-object route: `get_uid` lives on the concrete `BcCamera` and pointedly not
/// on `CameraDriver`, so the real body is dispatched from `run_support`.
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("uid requires a concrete BcCamera; not supported through CameraDriver")
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The trait route must refuse by name. `get_uid` is not a `CameraDriver`
	/// method, and a caller that reaches this arm skipped the concrete intercept in
	/// `run_support`; the message has to say which command was mis-routed.
	#[tokio::test]
	async fn the_trait_route_bails_naming_the_command_it_refuses() {
		let fake = bairelay_neolink_core::bc_protocol::FakeCameraBuilder::new().build();
		let err = run_via_driver(&*fake)
			.await
			.expect_err("get_uid is not a CameraDriver method");
		assert!(format!("{err:#}").contains("uid requires a concrete BcCamera"));
	}
}
