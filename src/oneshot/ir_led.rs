//! `ir-led` — the night-vision (IR) LEDs, `<LedState><state>`.
//!
//! Three states, not two: `auto` follows ambient light (what a field camera
//! normally runs), `on` forces the IR lit, `off` keeps it dark. The core models
//! this as [`LightState`] and reads it back from `get_ledstate`; the reported
//! state is the **re-read**, so a firmware that ignores the write shows up as
//! `raw` not matching what was asked. The status light on the housing is a
//! different tag (`lightState`) and a different command (`status-light`).

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::{CameraDriver, LightState};

use crate::cli::IrLedState;

use super::output::Outcome;

/// Read, and optionally change, the IR LEDs. Returns the state as the camera
/// holds it after the write.
pub async fn run(cam: &dyn CameraDriver, set: Option<IrLedState>) -> Result<Outcome> {
	if let Some(state) = set {
		let core = match state {
			IrLedState::Auto => LightState::Auto,
			IrLedState::On => LightState::On,
			IrLedState::Off => LightState::Off,
		};
		cam.irled_light_set(core)
			.await
			.context("irled_light_set failed")?;
	}
	let led = cam.get_ledstate().await.context("get_ledstate failed")?;
	Ok(Outcome::IrLed {
		state: normalise(&led.state).to_string(),
		raw: led.state,
	})
}

/// The camera prints `open` / `close` / `auto` for the IR switch. Anything else
/// is relayed in `raw` and shown here as-is: we do not guess a state the
/// firmware never documented.
fn normalise(raw: &str) -> &'static str {
	match raw.trim() {
		"auto" => "auto",
		"open" => "on",
		"close" => "off",
		_ => "unknown",
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc::xml::LedState;
	use bairelay_neolink_core::bc_protocol::{Error, FakeCameraBuilder};

	fn led_with(state: &str) -> LedState {
		LedState {
			state: state.into(),
			..Default::default()
		}
	}

	#[tokio::test]
	async fn read_auto_is_auto() {
		let fake = FakeCameraBuilder::new()
			.with_ledstate(|| Ok(led_with("auto")))
			.build();
		let outcome = run(&*fake, None).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::IrLed {
				state: "auto".into(),
				raw: "auto".into()
			}
		);
	}

	#[tokio::test]
	async fn read_open_is_on() {
		let fake = FakeCameraBuilder::new()
			.with_ledstate(|| Ok(led_with("open")))
			.build();
		let outcome = run(&*fake, None).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::IrLed {
				state: "on".into(),
				raw: "open".into()
			}
		);
	}

	#[tokio::test]
	async fn set_forces_the_core_state_then_reads_back() {
		let fake = FakeCameraBuilder::new()
			.with_ledstate(|| Ok(led_with("close")))
			.build();
		let outcome = run(&*fake, Some(IrLedState::Off)).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::IrLed {
				state: "off".into(),
				raw: "close".into()
			}
		);
		assert_eq!(
			*fake.calls().irled_light_set.lock().unwrap(),
			vec![LightState::Off]
		);
	}

	#[tokio::test]
	async fn unknown_text_is_reported_not_guessed() {
		let fake = FakeCameraBuilder::new()
			.with_ledstate(|| Ok(led_with("bogus")))
			.build();
		let outcome = run(&*fake, None).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::IrLed {
				state: "unknown".into(),
				raw: "bogus".into()
			}
		);
	}

	#[tokio::test]
	async fn read_error_propagates() {
		let fake = FakeCameraBuilder::new()
			.with_ledstate(|| Err(Error::Other("boom")))
			.build();
		let err = run(&*fake, None).await.unwrap_err();
		assert!(format!("{:#}", err).contains("get_ledstate failed"));
	}
}
