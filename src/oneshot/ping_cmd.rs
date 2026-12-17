//! `ping` — the Baichuan protocol ping (cmd 93).
//!
//! The reference client has a `ping` too, and it means something else entirely: it
//! probes HTTP connectivity to a host. This one asks whether *this session* is alive
//! — the TCP connection is up, the login is still held, and the camera is answering
//! protocol commands. On a battery camera that is the question that actually
//! separates "the radio is asleep" from "the camera is awake but not serving video",
//! and nothing else in the tool answers it without side effects.
//!
//! The round trip is timed here rather than in a wrapper, because the number an
//! operator wants is the one that includes the camera's own thinking time: a reply in
//! 30 ms says the camera was awake and idle, a reply in 3 s says the wake-up path was
//! paid for during the exchange. Both readings matter and neither is visible in the
//! transport-level timings.
//!
//! Nothing is read or written, so there is nothing to gate on abilities and nothing
//! to validate before connecting.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::Outcome;

/// Send one protocol ping and time the reply.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let started = Instant::now();
	cam.ping()
		.await
		.context("Ping (cmd 93): the camera refused or never answered")?;
	// Whole milliseconds: a sub-millisecond camera reply is not a finding, and
	// microsecond precision implies a accuracy this measurement does not have — the
	// send, the camera's own scheduling and the reply all sit inside it.
	let rtt_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
	Ok(Outcome::Ping { rtt_ms })
}

/// The op deadline. The default 30 s is right for a request/response command, but a
/// ping to a camera that is mid-wake-up answers on the camera's schedule, not ours;
/// the point of the command is to learn how long that takes. Still bounded — a
/// camera that will never answer should say so rather than hold the session open.
pub fn op_timeout() -> Duration {
	Duration::from_secs(60)
}

/// Trait-object route: `ping` lives on the concrete `BcCamera` and pointedly not on
/// `CameraDriver`, so the real body is dispatched from `run_support`.
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("ping requires a concrete BcCamera; not supported through CameraDriver")
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Longer than the request/response default, because the point of the command is
	/// to time a camera that may be waking up — but bounded, so a camera that will
	/// never answer says so instead of holding the session open.
	#[test]
	fn the_deadline_outlasts_a_wake_up_without_becoming_open_ended() {
		let budget = op_timeout();
		assert!(
			budget > Duration::from_secs(30),
			"a ping during a wake-up must not be cut off at the request/response \
			 default: {budget:?}"
		);
		assert!(budget <= Duration::from_secs(120), "{budget:?}");
	}

	#[tokio::test]
	async fn the_trait_route_bails_naming_the_command_it_refuses() {
		let fake = bairelay_neolink_core::bc_protocol::FakeCameraBuilder::new().build();
		let err = run_via_driver(&*fake)
			.await
			.expect_err("ping is not a CameraDriver method");
		assert!(format!("{err:#}").contains("ping requires a concrete BcCamera"));
	}
}
