//! `zoom` — the PTZ optical position (`<ZoomFocus>`).
//!
//! `ptz zoom <amount>` moves the lens by a **normalised** 0.0-1.0 amount, because
//! that is the only form the client can send without knowing the model. Reading is
//! the other half, and the numbers a camera prints are its own positions bounded
//! by its own limits — a `2500` between `0` and `5000` is not a percentage and not
//! a millimetre. They are printed as the camera gives them, with their bounds, so
//! the operator can see the range as well as the position; inventing a percentage
//! would be wrong for a model whose `zoomMax` is not 100.
//!
//! Read-only: there is no absolute "go to zoom position N" command in this
//! protocol, only the relative `ptz zoom`.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::Outcome;

/// Reads the zoom and focus positions with their bounds.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let zoom = cam.get_zoom().await.context("get_zoom failed")?;
	Ok(Outcome::Zoom {
		zoom_pos: zoom.zoom.cur_pos,
		zoom_max: zoom.zoom.max_pos,
		zoom_min: zoom.zoom.min_pos,
		focus_pos: zoom.focus.cur_pos,
		focus_max: zoom.focus.max_pos,
		focus_min: zoom.focus.min_pos,
	})
}

/// Trait-object route: `get_zoom` lives on the concrete `BcCamera` and pointedly
/// not on `CameraDriver`, so the real body is dispatched from `run_support`.
/// Reaching this arm means that branch was skipped (same convention as
/// `audio_settings::run_via_driver`).
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("zoom requires a concrete BcCamera; not supported through CameraDriver")
}
