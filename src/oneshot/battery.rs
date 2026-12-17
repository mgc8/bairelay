use anyhow::{Context, Result};
use bairelay_neolink_core::bc_protocol::CameraDriver;

use super::output::Outcome;

pub async fn run(cam: &dyn CameraDriver) -> Result<Outcome> {
	let info = cam.battery_info().await.context("battery_info failed")?;
	// Voltage is reported in millivolts (confirmed against captured
	// samples). Clamp percent to 100 — some Argus firmwares briefly
	// report 101 on warm boot. We surface mV as the integer the wire
	// uses, not as a converted float — see Outcome::Battery doc.
	// Absent tags stay absent: the outcome carries `Option` per field
	// and the formatters print "?" (or omit the key) instead of
	// inventing a zero.
	Ok(Outcome::Battery {
		percent: info.battery_percent.map(|p| p.min(100)),
		voltage_mv: info.voltage.filter(|v| *v >= 0).map(|v| v as u32),
		charge_status: info.charge_status,
		low_power: info.low_power.map(|f| f != 0),
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc::xml::BatteryInfo;
	use bairelay_neolink_core::bc_protocol::{Error, FakeCameraBuilder};

	#[tokio::test]
	async fn battery_happy_path_maps_fields() {
		let fake = FakeCameraBuilder::new()
			.with_battery_info(|| {
				Ok(BatteryInfo {
					battery_percent: Some(87),
					voltage: Some(3942),
					charge_status: Some("charging".into()),
					low_power: Some(0),
					..Default::default()
				})
			})
			.build();
		let outcome = run(&*fake).await.unwrap();
		assert_eq!(
			outcome,
			Outcome::Battery {
				percent: Some(87),
				voltage_mv: Some(3942),
				charge_status: Some("charging".into()),
				low_power: Some(false),
			}
		);
	}

	#[tokio::test]
	async fn battery_clamps_percent_to_100() {
		let fake = FakeCameraBuilder::new()
			.with_battery_info(|| {
				Ok(BatteryInfo {
					battery_percent: Some(101),
					voltage: Some(4200),
					charge_status: Some("none".into()),
					low_power: Some(1),
					..Default::default()
				})
			})
			.build();
		let outcome = run(&*fake).await.unwrap();
		let Outcome::Battery {
			percent, low_power, ..
		} = outcome
		else {
			panic!("wrong variant");
		};
		assert_eq!(percent, Some(100));
		assert_eq!(low_power, Some(true));
	}

	#[tokio::test]
	async fn battery_driver_error_propagates_with_context() {
		let fake = FakeCameraBuilder::new()
			.with_battery_info(|| Err(Error::Other("simulated")))
			.build();
		let err = run(&*fake).await.unwrap_err();
		assert!(format!("{:#}", err).contains("battery_info failed"));
	}
}
