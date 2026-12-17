//! `light-schedule` — the floodlight *plan* (`<FloodlightTask>`, cmd 438).
//!
//! `floodlight` is the manual hold: on for thirty seconds, then off. This is the
//! schedule behind it — the window during which the light is allowed to come on, how
//! long it stays, how bright, and what the camera calls night. The reference client's
//! `light spotlight` covers the manual case and stops there, so on this family the
//! plan is otherwise unreachable.
//!
//! # Read-only, and why that is not shyness
//!
//! The core parses `<FloodlightScheduleList>` as `maxNum` and nothing else: the
//! per-day entries are not modelled. Writing therefore cannot send the plan back —
//! it sends the header with no entries under it. The camera would keep the count and
//! lose the plan, which is the exact failure a diagnostic tool must not be the cause
//! of. So there is no write path here, and `schedule_entries` is labelled in the
//! output as capacity rather than content so nobody reads it as "32 schedules are
//! configured".
//!
//! The read is honest about the same gap: the whole block is carried as JSON, so a
//! tag the renderer never heard of still reaches the operator instead of being
//! silently absent.
//!
//! Reachable through the concrete `BcCamera` only: `get_floodlight_tasks` is not on
//! `CameraDriver` (the trait carries the *manual* toggles, which is what the services
//! need), so the real body is dispatched from `run_support`.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc::xml::FloodlightTask;
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::{LightScheduleInfo, Outcome};

/// Read `<FloodlightTask>` and report it.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let task = cam
		.get_floodlight_tasks()
		.await
		.context("FloodlightTask read (cmd 438): the camera refused or never answered")?;
	Ok(Outcome::LightSchedule { block: info(&task) })
}

/// Flatten the block, keeping the camera's own numbers and units: hours are hours,
/// duration is seconds, brightness is the percentage the camera printed. Nothing here
/// is converted into a percentage of a maximum that may not exist.
fn info(task: &FloodlightTask) -> LightScheduleInfo {
	LightScheduleInfo {
		version: task.version.clone(),
		channel: task.channel,
		enabled: task.enable != 0,
		duration: task.duration,
		brightness_cur: task.brightness_cur,
		brightness_max: task.brightness_max,
		brightness_min: task.brightness_min,
		start_hour: task.schedule.start_hour,
		end_hour: task.schedule.end_hour,
		alarm_mode: task.alarm_mode,
		last_alarm_mode: task.last_alarm_mode,
		preview_auto: task.preview_auto,
		light_cur: task.light_sens_threshold.light_cur,
		dark_cur: task.light_sens_threshold.dark_cur,
		multi_brightness: task.night_long_view_multi_brightness.enable != 0,
		detect_type: task.detect_type.clone(),
		schedule_entries: task.floodlight_schedule_list.max_num,
		json: json_of(task),
	}
}

/// The block as JSON. The core does not derive it for this type, and the fallback is
/// the honest one rather than a panic: an operator reading a diagnostic should never
/// be stopped by the formatter.
fn json_of(task: &FloodlightTask) -> String {
	serde_json::to_string(task).unwrap_or_else(|e| format!("{{\"serialisation error\": \"{e}\"}}"))
}

/// Trait-object route: see the module docs.
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("light-schedule requires a concrete BcCamera; not supported through CameraDriver")
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc::xml::{
		FloodlightScheduleList, LightSensThreshold, ScheduleFloodLight,
	};

	/// A block with distinctive values in every position the renderer reads, so a
	/// field swapped with a neighbour cannot pass as a match.
	fn task() -> FloodlightTask {
		FloodlightTask {
			version: "1.1".into(),
			channel: 2,
			alarm_mode: 1,
			enable: 1,
			last_alarm_mode: 2,
			preview_auto: 0,
			duration: 300,
			brightness_cur: 80,
			brightness_max: Some(100),
			brightness_min: Some(10),
			schedule: ScheduleFloodLight {
				start_hour: 18,
				start_min: Some(30),
				end_hour: 7,
				end_min: None,
			},
			light_sens_threshold: LightSensThreshold {
				min: None,
				max: None,
				light_cur: 40,
				dark_cur: 5,
				light_def: None,
				dark_def: None,
			},
			floodlight_schedule_list: FloodlightScheduleList { max_num: 32 },
			night_long_view_multi_brightness: Default::default(),
			detect_type: " humanVehicle".into(),
		}
	}

	#[test]
	fn every_named_field_comes_through_with_the_cameras_own_units() {
		let s = info(&task());
		assert_eq!(s.version, "1.1");
		assert_eq!(s.channel, 2);
		assert!(s.enabled, "enable 1 is on");
		// Seconds stay seconds, hours stay hours, percentages stay percentages:
		// nothing is normalised against a maximum that may not exist.
		assert_eq!(s.duration, 300);
		assert_eq!(s.brightness_cur, 80);
		assert_eq!((s.brightness_max, s.brightness_min), (Some(100), Some(10)));
		assert_eq!((s.start_hour, s.end_hour), (18, 7));
		assert_eq!((s.light_cur, s.dark_cur), (40, 5));
		assert_eq!((s.alarm_mode, s.last_alarm_mode, s.preview_auto), (1, 2, 0));
		assert!(!s.multi_brightness);
		// The camera's own spelling, leading space included: trimming it would be
		// rewriting what the firmware printed.
		assert_eq!(s.detect_type, " humanVehicle");
	}

	#[test]
	fn the_schedule_number_is_carried_as_the_capacity_it_is() {
		// 32 is what the firmware says *could* exist. Nothing here may imply it is a
		// count of configured plans — the renderer carries the caveat alongside it.
		assert_eq!(info(&task()).schedule_entries, 32);
	}

	#[test]
	fn a_block_with_no_brightness_bounds_keeps_them_absent() {
		let mut t = task();
		t.brightness_max = None;
		t.brightness_min = None;
		let s = info(&t);
		assert_eq!(s.brightness_max, None, "no bound is invented");
		assert_eq!(s.brightness_min, None);
	}

	#[test]
	fn an_unnamed_tag_still_arrives_in_the_carried_block() {
		// The reason the whole block rides along: a tag this build never named must
		// still reach the operator instead of being silently absent.
		let json = info(&task()).json;
		let v: serde_json::Value = serde_json::from_str(&json).unwrap();
		assert_eq!(v["duration"], 300);
		// The exact spelling the core serialises, tag and attribute together.
		assert_eq!(
			v["FloodlightScheduleList"]["maxNum"], 32,
			"the whole block rides along: {json}"
		);
		// `startMin` is parsed by the core but not named by the renderer; it survives.
		assert_eq!(v["schedule"]["startMin"], 30, "{json}");
	}

	#[tokio::test]
	async fn the_trait_route_bails_naming_the_command_it_refuses() {
		let fake = bairelay_neolink_core::bc_protocol::FakeCameraBuilder::new().build();
		let err = run_via_driver(&*fake)
			.await
			.expect_err("get_floodlight_tasks is not a CameraDriver method");
		assert!(format!("{err:#}").contains("light-schedule requires a concrete BcCamera"));
	}
}
