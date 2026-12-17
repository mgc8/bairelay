//! `support` — what the camera says it has (`<Support>`).
//!
//! The block carries some forty hardware flags: disk count, channels, PTZ mode,
//! email, recording, talk, Wi-Fi, RTSP… The renderer prints the whole block as
//! JSON instead of picking a handful of named lines, because the flag an operator
//! needs is regularly the one nobody thought to name — and a summary that drops
//! fields is how a diagnostic starts saying "the camera has no SD slot" when the
//! camera printed `diskNum` and the renderer simply never looked at it.
//!
//! The handful of fields pulled into the outcome alongside the JSON
//! (`disk_num`, `channel_num`, `ptz_mode`, `email`, `record`, `audio_talk`) exist
//! for the human summary line only. `abilities` answers the *permissions*
//! question (`abilityInfo`); this answers the *hardware* question, and the two
//! disagree on this family — which is exactly why both exist.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc::xml::Support;
use bairelay_neolink_core::bc_protocol::CameraDriver;

use super::output::Outcome;

/// Reads the support block and re-serialises it as JSON.
pub async fn run(cam: &dyn CameraDriver) -> Result<Outcome> {
	let support = cam.get_support().await.context("get_support failed")?;
	Ok(Outcome::Support {
		json: json_of(&support),
		disk_num: support.disk_num,
		channel_num: support.channel_num,
		ptz_mode: support.ptz_mode.clone(),
		email: support.email,
		record: support.record,
		audio_talk: support.audio_talk,
	})
}

/// The block as JSON. Serialisation cannot realistically fail for this type (all
/// fields are `Option<numeric>` or `Option<String>`), but the fallback is the
/// honest one rather than a panic: an operator reading a diagnostic should never
/// be stopped by the formatter.
fn json_of(support: &Support) -> String {
	serde_json::to_string(support)
		.unwrap_or_else(|e| format!("{{\"serialisation error\": \"{e}\"}}"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc_protocol::{Error, FakeCameraBuilder};

	fn support() -> Support {
		Support {
			disk_num: Some(0),
			channel_num: Some(1),
			ptz_mode: Some("pt".into()),
			email: Some(1),
			record: Some(0),
			audio_talk: Some(1),
			..Default::default()
		}
	}

	#[tokio::test]
	async fn the_named_flags_come_through() {
		let fake = FakeCameraBuilder::new()
			.with_support(|| Ok(support()))
			.build();
		let Outcome::Support {
			disk_num,
			channel_num,
			ptz_mode,
			email,
			record,
			audio_talk,
			..
		} = run(&*fake).await.unwrap()
		else {
			panic!("wrong outcome")
		};
		assert_eq!((disk_num, channel_num), (Some(0), Some(1)));
		assert_eq!(ptz_mode.as_deref(), Some("pt"));
		assert_eq!((email, record, audio_talk), (Some(1), Some(0), Some(1)));
	}

	/// A flag nobody named must still reach the operator through `json`: the
	/// whole point of carrying the block is not to lose the unforecast field.
	#[tokio::test]
	async fn an_unnamed_flag_survives_in_the_json() {
		// `Support` is not `Clone` (the core builds it once per reply), so the
		// closure builds the block it hands out.
		let fake = FakeCameraBuilder::new()
			.with_support(|| {
				let mut bloc = support();
				bloc.wifi = Some(1);
				Ok(bloc)
			})
			.build();
		let Outcome::Support { json, .. } = run(&*fake).await.unwrap() else {
			panic!("wrong")
		};
		assert!(
			json.contains("\"wifi\":1"),
			"the unforecast flag is gone: {json}"
		);
	}

	#[tokio::test]
	async fn error_propagates() {
		let fake = FakeCameraBuilder::new()
			.with_support(|| Err(Error::Other("boom")))
			.build();
		assert!(format!("{:#}", run(&*fake).await.unwrap_err()).contains("get_support failed"));
	}
}
