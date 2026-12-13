//! Handles battery related messages
//!
//! There are primarily two messages:
//! - BatteryInfoList which the camera sends as part of its login info
//! - BatteryInfo which the client can request on demand
//!

use super::{BcCamera, PrintFormat, Result};
use crate::{
	bc::{model::*, xml::BatteryInfo},
	Error,
};
use std::sync::Arc;

/// What one decoded `<BatteryInfoList>` (frame 252) carried.
///
/// The push is camera-initiated: the binary installs a handler with
/// [`BcCamera::on_battery_info_list`] and reacts to each frame here.
/// Measured fields are `Option` — an absent tag stays absent, so a
/// publisher must never emit a fabricated default from a push.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatteryPush {
	/// The `batteryPercent` the camera printed, if any.
	pub battery_percent: Option<u32>,
	/// The full record, fields the camera omitted left as `None`.
	pub info: BatteryInfo,
}

/// Callback invoked on every `<BatteryInfoList>` push (msg 252).
pub type BatteryPushHandler = Arc<dyn Fn(BatteryPush) + Send + Sync>;

#[cfg(test)]
use crate::bc::xml::BcXml;
#[cfg(test)]
use crate::bc_protocol::connection::mock::{reply_200_xml, MockConnection};

impl BcCamera {
	/// Install a handler on the camera-initiated `<BatteryInfoList>`
	/// push (msg 252).
	///
	/// The camera emits this frame on login and on low-battery events —
	/// and, on some firmwares, once per second while a stream is open.
	/// The callback receives every decoded frame; any rate limiting
	/// (e.g. "publish at most once a minute") belongs to the caller, not
	/// here. Installing twice replaces the previous handler: the
	/// connection's handler table is keyed by message id.
	pub async fn on_battery_info_list<F>(&self, handler: F) -> Result<()>
	where
		F: Fn(BatteryPush) + Send + Sync + 'static,
	{
		let connection = self.get_connection();
		let handler = Arc::new(handler);
		connection
			.handle_msg(MSG_ID_BATTERY_INFO_LIST, move |bc| {
				let handler = Arc::clone(&handler);
				Box::pin(async move {
					if let Bc {
						body:
							BcBody::ModernMsg(ModernMsg {
								payload:
									Some(BcPayloads::BcXml(BcXml {
										battery_list: Some(battery_list),
										..
									})),
									..
								}),
							..
						} = bc
					{
						// One frame can carry several entries; each camera on
						// the channel is its own BatteryInfo. Hand every one to
						// the callback — a single-camera session sees one.
						for battery in battery_list.battery_info.iter() {
							handler(BatteryPush {
								battery_percent: battery.battery_percent,
								info: battery.clone(),
							});
						}
					}
					Option::<Bc>::None
				})
			})
			.await?;
		Ok(())
	}

	/// Create a handller to respond to battery messages
	/// These messages are sent by the camera on login and maybe
	/// also on low battery events
	///
	/// CLI-only convenience: prints the pushed values in the requested
	/// format. The bridge never uses this path — it installs its own
	/// handler with [`Self::on_battery_info_list`] so nothing is
	/// `println!`ed on the published path.
	pub async fn monitor_battery(&self, format: PrintFormat) -> Result<()> {
		self.on_battery_info_list(move |push| match format {
			PrintFormat::None => {}
			PrintFormat::Human => {
				let battery = &push.info;
				println!(
					"==Battery==\n\
                                    Charge: {}%,\n
                                    Temperature: {}°C,\n
                                    LowPower: {},\n
                                    Adapter: {},\n
                                    ChargeStatus: {},\n
                                    ",
					fmt_opt_num(battery.battery_percent),
					fmt_opt_num(battery.temperature),
					match battery.low_power {
						Some(1) => "true",
						_ => "false",
					},
					fmt_opt_str(&battery.adapter_status),
					fmt_opt_str(&battery.charge_status),
				);
			}
			PrintFormat::Xml => {
				let bat_ser = String::from_utf8({
					let mut ser_buf = bytes::BytesMut::new();
					let parsed =
						quick_xml::se::to_writer(&mut ser_buf, &push.info)
							.map(|_| ser_buf);
					parsed.expect("Could not serialise data").to_vec()
				})
					.expect("Should be UTF8");
				println!("{}", bat_ser);
			}
		})
		.await
	}

	/// Requests the current battery status of the camera
	pub async fn battery_info(&self) -> Result<BatteryInfo> {
		let connection = self.get_connection();

		let msg_num = self.new_message_num();
		let mut sub = connection.subscribe(MSG_ID_BATTERY_INFO, msg_num).await?;

		let msg = Bc {
			meta: BcMeta {
				msg_id: MSG_ID_BATTERY_INFO,
				channel_id: self.channel_id,
				msg_num,
				stream_type: 0,
				response_code: 0,
				class: 0x6414,
			},
			body: BcBody::ModernMsg(ModernMsg {
				extension: Some(Extension {
					channel_id: Some(self.channel_id),
					..Default::default()
				}),
				payload: None,
			}),
		};

		sub.send(msg).await?;
		let msg = sub.recv().await?;

		if let Bc {
			meta: BcMeta {
				response_code: 200, ..
			},
			body:
				BcBody::ModernMsg(ModernMsg {
					payload:
						Some(BcPayloads::BcXml(BcXml {
							battery_info: Some(battery_info),
							..
						})),
						..
					}),
					..
		} = msg
		{
			Ok(battery_info)
		} else {
			Err(Error::UnintelligibleReply {
				reply: std::sync::Arc::new(msg),
				why: "The camera did not accept the battery info (maybe no battery) command.",
			})
		}
	}
}

/// Render an optional number for the human printout: `?` when the
/// camera did not print the tag, the value when it did.
fn fmt_opt_num<T: std::fmt::Display>(v: Option<T>) -> String {
	v.map(|v| v.to_string()).unwrap_or_else(|| "?".to_string())
}

/// Render an optional string for the human printout: `?` when absent.
fn fmt_opt_str(v: &Option<String>) -> String {
	v.clone().unwrap_or_else(|| "?".to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn battery_info_happy_path_parses_reply() {
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_BATTERY_INFO)
			.reply_with(|req| {
				reply_200_xml(
					req,
					BcXml {
						battery_info: Some(BatteryInfo {
							battery_percent: Some(73),
							temperature: Some(21),
							charge_status: Some("chargeComplete".to_string()),
							..Default::default()
						}),
						..Default::default()
					},
				)
			})
			.build()
			.await;

		let cam = BcCamera::from_mock_connection(mock).await;
		let info = cam
			.battery_info()
			.await
			.expect("battery_info should succeed");
		assert_eq!(info.battery_percent, Some(73));
		assert_eq!(info.temperature, Some(21));
		assert_eq!(info.charge_status.as_deref(), Some("chargeComplete"));
	}

	#[tokio::test]
	async fn battery_info_non_200_returns_err() {
		// Empty reply (no battery_info xml) triggers the
		// `UnintelligibleReply` branch even with response_code 200.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_BATTERY_INFO)
			.reply_with(|req| reply_200_xml(req, BcXml::default()))
			.build()
			.await;

		let cam = BcCamera::from_mock_connection(mock).await;
		let err = cam.battery_info().await.expect_err("should fail");
		assert!(matches!(err, Error::UnintelligibleReply { .. }));
	}

	/// Push a 252 frame into the mock source and drain the poller.
	async fn push_battery_frame(injector: &crate::bc_protocol::connection::mock::MockInjector) {
		use crate::bc::xml::{BatteryInfo, BatteryList};
		let push = Bc::new_from_xml(
			BcMeta {
				msg_id: MSG_ID_BATTERY_INFO_LIST,
				channel_id: 0,
				msg_num: 0,
				stream_type: 0,
				response_code: 0,
				class: 0x6414,
			},
			BcXml {
				battery_list: Some(BatteryList {
					battery_info: vec![BatteryInfo {
						battery_percent: Some(55),
						temperature: Some(25),
						low_power: Some(1),
						adapter_status: Some("charging".into()),
						charge_status: Some("chargeNormal".into()),
						..Default::default()
					}],
					..Default::default()
				}),
				..Default::default()
			},
		);
		injector.push(push).await;
		tokio::time::sleep(std::time::Duration::from_millis(30)).await;
	}

	/// The original CLI path: register the print handler, push one
	/// 252 frame, make sure the frame is consumed without panic.
	async fn exercise_monitor_battery(format: PrintFormat) {
		let mock = MockConnection::new().build().await;
		let injector = mock.injector();
		let cam = BcCamera::from_mock_connection(mock).await;
		cam.monitor_battery(format).await.expect("register");
		tokio::task::yield_now().await;
		tokio::time::sleep(std::time::Duration::from_millis(20)).await;
		push_battery_frame(&injector).await;
	}

	/// The bridge path: a handler installed with
	/// `on_battery_info_list` receives every decoded 252 frame.
	#[tokio::test]
	async fn on_battery_info_list_push_reaches_callback() {
		let mock = MockConnection::new().build().await;
		let injector = mock.injector();
		let cam = BcCamera::from_mock_connection(mock).await;
		let seen: Arc<std::sync::Mutex<Vec<BatteryPush>>> =
			Arc::new(std::sync::Mutex::new(Vec::new()));
		let seen_c = Arc::clone(&seen);
		cam.on_battery_info_list(move |push| {
				seen_c.lock().unwrap().push(push);
			})
			.await
			.expect("register");
		tokio::task::yield_now().await;
		tokio::time::sleep(std::time::Duration::from_millis(20)).await;
		push_battery_frame(&injector).await;
		let captured = seen.lock().unwrap().clone();
		assert_eq!(captured.len(), 1, "one push frame must reach the callback");
		assert_eq!(captured[0].battery_percent, Some(55));
		assert_eq!(captured[0].info.temperature, Some(25));
		assert_eq!(captured[0].info.low_power, Some(1));
		assert_eq!(captured[0].info.voltage, None);
	}

#[tokio::test]
	async fn monitor_battery_none_format_silent_path() {
		exercise_monitor_battery(PrintFormat::None).await;
	}

	#[tokio::test]
	async fn monitor_battery_human_format_path() {
		exercise_monitor_battery(PrintFormat::Human).await;
	}

	#[tokio::test]
	async fn monitor_battery_xml_format_path() {
		exercise_monitor_battery(PrintFormat::Xml).await;
	}
}
