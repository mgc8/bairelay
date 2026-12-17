//! `link` — how the camera says it is connected (`<LinkType>`).
//!
//! One read-only command. `<LinkType>` prints a single `<type>` (`LAN` on a wired
//! camera, a Wi-Fi spelling on a battery one) and the bridge keeps it verbatim:
//! the exact set of strings firmwares use is not documented, so guessing a
//! normalisation would turn an unfamiliar link into a wrong one. It earns its
//! place because a battery camera that keeps sleeping usually does so on a weak
//! link, and this is the cheapest thing to check before blaming the wake logic.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::CameraDriver;

use super::output::Outcome;

/// Reads the link type as the camera printed it.
pub async fn run(cam: &dyn CameraDriver) -> Result<Outcome> {
	let link = cam.get_linktype().await.context("get_linktype failed")?;
	Ok(Outcome::Link {
		link_type: link.link_type,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc::xml::LinkType;
	use bairelay_neolink_core::bc_protocol::{Error, FakeCameraBuilder};

	#[tokio::test]
	async fn lan_is_relayed_verbatim() {
		let fake = FakeCameraBuilder::new()
			.with_linktype(|| {
				Ok(LinkType {
					link_type: "LAN".into(),
				})
			})
			.build();
		let outcome = run(&*fake).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::Link {
				link_type: "LAN".into()
			}
		);
	}

	#[tokio::test]
	async fn an_unfamiliar_spelling_is_not_rewritten() {
		let fake = FakeCameraBuilder::new()
			.with_linktype(|| {
				Ok(LinkType {
					link_type: "WIFI24G".into(),
				})
			})
			.build();
		let outcome = run(&*fake).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::Link {
				link_type: "WIFI24G".into()
			}
		);
	}

	#[tokio::test]
	async fn error_propagates() {
		let fake = FakeCameraBuilder::new()
			.with_linktype(|| Err(Error::Other("boom")))
			.build();
		assert!(format!("{:#}", run(&*fake).await.unwrap_err()).contains("get_linktype failed"));
	}
}
