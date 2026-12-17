//! Storage and recording-calendar reads: msg 102 `<HddInfoList>`, msg 142
//! `<DayRecords>`, and msg 318 per-channel `<VersionInfo>`.
//!
//! Provenance, because none of the three was ever observed on bairelay's own
//! field camera before this module:
//!
//! - **102** — request shape from the reference client's executed code
//!   (`sendXml({ cmdId: 102 })` — header only, no body, no Extension);
//!   replies captured 2026-09-22 on a standalone E1 Outdoor PoE and on a
//!   Home Hub child. CODE-EXEC + CAPTURE.
//! - **142** — request and replies captured from the official app 2026-09-20
//!   (standalone E1 Outdoor PoE v3.1.0.5223; Home Hub v3.3.0.456, child
//!   channels 0/1/3 — live-verified batching three channels into one call).
//!   CAPTURE for both directions.
//! - **318** — request and reply captured (hub child channel 0). The one
//!   field that is CODE-EVIDENCE rather than capture: the reference client's
//!   generic channel extension carries only `<channelId>`, while the
//!   captured 318 request also carries `<chnType>`; bairelay sends what the
//!   capture shows.
//!
//! All three are core-level reads: the driver trait, MQTT, and the CLI stay
//! untouched — a later tranche can expose them once they have been seen on
//! real cameras through this code. None of them is ability-gated: no
//! `abilityInfo` token has ever been documented or observed for storage,
//! the calendar, or per-channel version, and gating on an invented token
//! would refuse the command on every camera.

use super::{BcCamera, Error, Result};
use crate::bc::{model::*, xml::*};

#[cfg(test)]
use crate::bc_protocol::connection::mock::{
	inspect_xml, reply_200_empty, reply_200_xml, reply_err_code, MockConnection,
};

/// One channel asked about by [`BcCamera::get_day_records`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayRecordsChannel<'a> {
	/// Logical channel (0 on a standalone camera).
	pub channel: u8,
	/// The device UID — what actually selects the camera on a hub.
	pub uid: &'a str,
}

/// One day with footage, from [`BcCamera::get_day_records`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDay {
	/// Day of month, 1-based (the wire's zero-based index plus one).
	pub day: u8,
	/// Footage kind — open vocabulary, `normal` is the only value observed.
	pub kind: String,
}

/// One channel's answer from [`BcCamera::get_day_records`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDays {
	/// Position in the request, as the camera echoed it.
	pub index: u8,
	/// The channel the camera answered for — on a hub this follows the
	/// **uid**, not necessarily the `channel` the request named.
	pub channel_id: Option<u8>,
	/// Days with footage. `None` means the reply carried no `<dayTypeList>`
	/// for this entry at all; `Some(vec![])` is the captured empty-month
	/// answer `<dayTypeList/>` — "asked, and there is nothing", which is a
	/// different sentence from "the answer has no list".
	pub days: Option<Vec<RecordedDay>>,
}

/// Days in `month` (1-12) of `year`, Gregorian.
pub const fn days_in_month(year: u16, month: u8) -> u8 {
	match month {
		1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
		4 | 6 | 9 | 11 => 30,
		2 => {
			if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) {
				29
			} else {
				28
			}
		}
		// Callers validate month 1-12 first; this arm only keeps the
		// function total.
		_ => 0,
	}
}

/// What kind of `<HddInfoList>` answer a 200 carried. Distinguishing these
/// three is the point: an unmounted camera and a confused one must not read
/// the same.
#[derive(Debug, PartialEq, Eq)]
pub enum HddInfoAnswer {
	/// The camera named its volumes (possibly zero of them).
	Volumes(Vec<HddInfo>),
	/// 200 with a body, but no `<HddInfoList>` in it.
	NoCarrier,
	/// 200 with no body at all.
	NoPayload,
}

impl BcCamera {
	/// Msg 102: the camera's own view of its storage volumes.
	///
	/// A non-200 is an [`Error::CameraServiceUnavailable`] — a refusal is an
	/// answer, not a state of the card. A 200 is mapped to
	/// `HddInfoAnswer` rather than collapsed into "a list of zero volumes":
	/// *"no card mounted"* (`Volumes([])`), *"answered but I could not read
	/// it"* (`NoCarrier`) and *"answered with nothing"* (`NoPayload`) are
	/// three different sentences, and the operator needs the right one.
	///
	/// Sizes are relayed exactly as the camera split them — see
	/// [`HddInfo::capacity_mb`] for the reading rule.
	pub async fn get_hdd_info_list(&self) -> Result<HddInfoAnswer> {
		let connection = self.get_connection();
		let msg_num = self.new_message_num();
		let mut sub = connection
			.subscribe(MSG_ID_GET_HDD_INFO_LIST, msg_num)
			.await?;
		// Header only: the reference client sends `sendXml({ cmdId: 102 })`
		// with no channel argument — no body, no Extension.
		let get = Bc::new_from_meta(BcMeta {
			msg_id: MSG_ID_GET_HDD_INFO_LIST,
			channel_id: self.channel_id,
			msg_num,
			response_code: 0,
			stream_type: 0,
			class: 0x6414,
		});
		sub.send(get).await?;
		let msg = sub.recv().await?;
		if msg.meta.response_code != 200 {
			return Err(Error::CameraServiceUnavailable {
				id: msg.meta.msg_id,
				code: msg.meta.response_code,
			});
		}
		// Move the volumes out (the `version()` pattern): a reply is read
		// once, and cloning every xml model into every reader is not the
		// contract this core keeps.
		Ok(match msg.body {
			BcBody::ModernMsg(ModernMsg {
				payload:
					Some(BcPayloads::BcXml(BcXml {
						hdd_info_list: Some(list),
						..
					})),
				..
			}) => HddInfoAnswer::Volumes(list.volumes),
			BcBody::ModernMsg(ModernMsg {
				payload: Some(BcPayloads::BcXml(_)),
				..
			}) => HddInfoAnswer::NoCarrier,
			_ => HddInfoAnswer::NoPayload,
		})
	}

	/// Msg 142: which days of one calendar month hold footage, for one or
	/// more channels in a single call.
	///
	/// The month is the camera's **own wall calendar** — a window of
	/// `y/m/1 00:00:00` to `y/m/last-day 23:59:59`, exactly as the app
	/// captures it; there is no instant to convert and no time zone
	/// involved.
	///
	/// Channels are addressed **in the body**: each entry names a channel
	/// and its `<uid>`, and on a hub the uid is what selects the camera (the
	/// captures show a mismatched channel/uid pair answered with the *uid*'s
	/// channel's days). The request's Extension is deliberately absent —
	/// the captures carry none, and a bodyless 142 answers 400.
	///
	/// The answer per channel distinguishes "empty month" (`Some(vec![])`,
	/// the captured `<dayTypeList/>`) from "no list in the answer" (`None`).
	/// A reply whose entry count does not match the request is an
	/// [`Error::UnintelligibleReply`] — pairing answers to requests by
	/// position is what the echoed `<index>` is for, and a mismatch makes
	/// every pairing suspect.
	pub async fn get_day_records(
		&self,
		year: u16,
		month: u8,
		channels: &[DayRecordsChannel<'_>],
	) -> Result<Vec<ChannelDays>> {
		// Validate before touching the wire — waking a battery camera to
		// refuse an impossible month is the exact waste this project
		// refuses.
		if !(1970..=9999).contains(&year) {
			return Err(Error::Usage(format!(
				"day records: year {year} is outside 1970-9999"
			)));
		}
		if !(1..=12).contains(&month) {
			return Err(Error::Usage(format!(
				"day records: month {month} is not 1-12"
			)));
		}
		if channels.is_empty() {
			return Err(Error::Usage(
				"day records: at least one channel (with its uid) must be named".to_string(),
			));
		}
		if channels.len() > u8::MAX as usize {
			// The wire's <index> is a u8; asking for 256 channels in one
			// month is not a thing the captures show.
			return Err(Error::Usage(format!(
				"day records: {} channels in one call exceeds the wire's 255",
				channels.len()
			)));
		}
		for entry in channels {
			if entry.uid.is_empty() {
				return Err(Error::Usage(format!(
					"day records: channel {} was named with an empty uid",
					entry.channel
				)));
			}
		}
		let last_day = days_in_month(year, month);
		let connection = self.get_connection();
		let msg_num = self.new_message_num();
		let mut sub = connection
			.subscribe(MSG_ID_GET_DAY_RECORDS, msg_num)
			.await?;
		let day_records = BcXml {
			day_records: Some(DayRecords {
				version: xml_ver(),
				start_time: Some(BcDateTime {
					year: Some(year),
					month: Some(month),
					day: Some(1),
					hour: Some(0),
					minute: Some(0),
					second: Some(0),
				}),
				end_time: Some(BcDateTime {
					year: Some(year),
					month: Some(month),
					day: Some(last_day),
					hour: Some(23),
					minute: Some(59),
					second: Some(59),
				}),
				list: DayRecordList {
					records: channels
						.iter()
						.enumerate()
						.map(|(i, ch)| DayRecord {
							index: Some(i as u8),
							channel_id: Some(ch.channel),
							uid: Some(ch.uid.to_string()),
							day_types: None,
						})
						.collect(),
				},
			}),
			..Default::default()
		};
		let get = Bc::new_from_xml(
			BcMeta {
				msg_id: MSG_ID_GET_DAY_RECORDS,
				channel_id: self.channel_id,
				msg_num,
				response_code: 0,
				stream_type: 0,
				class: 0x6414,
			},
			day_records,
		);
		sub.send(get).await?;
		let msg = sub.recv().await?;
		if msg.meta.response_code != 200 {
			return Err(Error::CameraServiceUnavailable {
				id: msg.meta.msg_id,
				code: msg.meta.response_code,
			});
		}
		let xml = match &msg.body {
			BcBody::ModernMsg(ModernMsg {
				payload: Some(BcPayloads::BcXml(xml)),
				..
			}) => xml,
			_ => {
				return Err(Error::UnintelligibleReply {
					reply: std::sync::Arc::new(msg),
					why: "Expected a DayRecords message but none was received",
				})
			}
		};
		let Some(reply) = xml.day_records.as_ref() else {
			return Err(Error::UnintelligibleReply {
				reply: std::sync::Arc::new(msg),
				why: "Expected a DayRecords message but the reply carried no <DayRecords>",
			});
		};
		if reply.list.records.len() != channels.len() {
			return Err(Error::UnintelligibleReply {
				reply: std::sync::Arc::new(msg),
				why: "The DayRecords reply answered a different number of channels than were asked",
			});
		}
		Ok(reply
			.list
			.records
			.iter()
			.map(|entry| ChannelDays {
				index: entry.index.unwrap_or(0),
				channel_id: entry.channel_id,
				days: entry.day_types.as_ref().map(|list| {
					list.days
						.iter()
						.filter_map(|d| {
							d.index.map(|zero_based| RecordedDay {
								day: zero_based + 1,
								kind: d.day_type.clone().unwrap_or_default(),
							})
						})
						.collect()
				}),
			})
			.collect())
	}

	/// Msg 318: the `<VersionInfo>` of **one channel** of an NVR/hub.
	///
	/// The channel is named in the Extension — `<channelId>` plus
	/// `<chnType>`, both in the captured request. `chn_type` is not the
	/// channel number: in the captures it is the child's own `type` from the
	/// hub's `channelinfo` push (children report `0`), which is why the
	/// caller supplies it. The reference client's generic channel extension
	/// sends only `<channelId>`; bairelay sends what the capture shows, and
	/// both spellings are documented here because the difference has never
	/// been probed against a live hub from this code.
	///
	/// Like [`version`](Self::version), a non-200 is
	/// [`Error::CameraServiceUnavailable`] and a 200 without the block is
	/// [`Error::UnintelligibleReply`] — a channel that has no version is a
	/// wrong-sent request, not a camera worth reporting as silent.
	///
	/// [`version`]: Self::version
	pub async fn channel_version(&self, channel: u8, chn_type: u8) -> Result<VersionInfo> {
		let connection = self.get_connection();
		let msg_num = self.new_message_num();
		let mut sub = connection
			.subscribe(MSG_ID_GET_CHANNEL_VERSION, msg_num)
			.await?;
		let get = Bc::new(
			BcMeta {
				msg_id: MSG_ID_GET_CHANNEL_VERSION,
				// The extension carries the *target*; the header channel stays
				// this session's, exactly as the capture's Extension-vs-header
				// split shows (header 89/27/36 session counters, Extension 0).
				channel_id: self.channel_id,
				msg_num,
				response_code: 0,
				stream_type: 0,
				class: 0x6414,
			},
			Some(Extension {
				channel_id: Some(channel),
				chn_type: Some(chn_type),
				..Default::default()
			}),
			None,
		);
		sub.send(get).await?;
		let msg = sub.recv().await?;
		if msg.meta.response_code != 200 {
			return Err(Error::CameraServiceUnavailable {
				id: msg.meta.msg_id,
				code: msg.meta.response_code,
			});
		}
		// The deferred-move pattern of `version()`: the block is only moved
		// out on the path that succeeds, so `msg` is still whole for the
		// error.
		let info;
		match msg.body {
			BcBody::ModernMsg(ModernMsg {
				payload:
					Some(BcPayloads::BcXml(BcXml {
						version_info: Some(block),
						..
					})),
				..
			}) => {
				info = block;
			}
			_ => {
				return Err(Error::UnintelligibleReply {
					reply: std::sync::Arc::new(msg),
					why: "Expected a VersionInfo message for the channel but none was received",
				})
			}
		}
		Ok(info)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The captured standalone reply, verbatim in tags and values.
	const STANDALONE_102: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<HddInfoList version="1.1">
<HddInfo>
<number>0</number>
<capacity>238</capacity>
<capacityM>271</capacityM>
<format>1</format>
<mount>1</mount>
<remainSize>1</remainSize>
<remainSizeM>0</remainSizeM>
</HddInfo>
</HddInfoList>
</body>"#;

	/// The captured hub reply: same card described twice over (bytes + split
	/// pair), plus `type`/`index`, and a `number` that is not an ordinal.
	const HUB_102: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<HddInfoList version="1.1">
<HddInfo>
<number>17</number>
<capacity>58</capacity>
<capacityM>239</capacityM>
<format>1</format>
<mount>1</mount>
<remainSize>2</remainSize>
<remainSizeM>662</remainSizeM>
<capacityV2>62528618496</capacityV2>
<remainSizeV2>2841772032</remainSizeV2>
<type>1</type>
<index>1</index>
</HddInfo>
</HddInfoList>
</body>"#;

	/// A camera whose one scripted reply is `xml`, parsed exactly as the
	/// capture holds it — so every test below reads the wire bytes the app
	/// produced, not a hand-written approximation of them.
	async fn camera_replying_to(msg_id: u32, xml: &str) -> BcCamera {
		let body = xml.to_string();
		let mock = MockConnection::new()
			.expect_msg(msg_id)
			.reply_with(move |req| {
				let parsed = BcXml::try_parse(body.as_bytes())
					.unwrap_or_else(|e| panic!("test fixture must parse: {e}\n{body}"));
				reply_200_xml(req, parsed)
			})
			.build()
			.await;
		BcCamera::from_mock_connection(mock).await
	}

	#[tokio::test]
	async fn hdd_info_list_parses_standalone_capture() {
		let cam = camera_replying_to(MSG_ID_GET_HDD_INFO_LIST, STANDALONE_102).await;
		let answer = cam.get_hdd_info_list().await.expect("ok");
		let HddInfoAnswer::Volumes(volumes) = answer else {
			panic!("expected Volumes, got {answer:?}");
		};
		assert_eq!(volumes.len(), 1);
		let v = &volumes[0];
		assert_eq!(v.number, Some(0));
		assert_eq!(v.capacity, Some(238));
		assert_eq!(v.capacity_m, Some(271));
		assert_eq!(v.format, Some(1));
		assert_eq!(v.mount, Some(1));
		// The trap the reference library fell into: capacity alone reads
		// 238 GB; the card is 238 × 1024 + 271 MB.
		assert_eq!(v.capacity_mb(), Some(238 * 1024 + 271));
		assert_eq!(v.remain_mb(), Some(1024));
		// Older firmware sends no V2 pair and no hub-only tags.
		assert_eq!(v.capacity_v2, None);
		assert_eq!(v.storage_type, None);
	}

	#[tokio::test]
	async fn hdd_info_list_parses_hub_capture_with_v2_sizes() {
		let cam = camera_replying_to(MSG_ID_GET_HDD_INFO_LIST, HUB_102).await;
		let HddInfoAnswer::Volumes(volumes) = cam.get_hdd_info_list().await.expect("ok") else {
			panic!("expected Volumes");
		};
		let v = &volumes[0];
		assert_eq!(v.number, Some(17));
		assert_eq!(v.capacity_v2, Some(62_528_618_496));
		// The V2 byte count is authoritative: 62528618496 / 1024² is 59
		// truncated (the hub's own split pair says 58 × 1024 + 239 =
		// 61647 MB — the byte count is finer, and the reference reader takes
		// it the same way).
		assert_eq!(v.capacity_mb(), Some(59_631));
		assert_eq!(v.remain_mb(), Some(2710));
		assert_eq!(v.storage_type, Some(1));
		assert_eq!(v.index, Some(1));
	}

	#[tokio::test]
	async fn hdd_info_list_sends_header_only_request() {
		// Reference code sends 102 with no channel argument: no Extension,
		// no body. The mock reply inspects what actually went out.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_HDD_INFO_LIST)
			.reply_with(|req| {
				assert!(
					matches!(
						&req.body,
						BcBody::ModernMsg(ModernMsg {
							extension: None,
							payload: None
						})
					),
					"102 must be header-only, got {:?}",
					req.body
				);
				reply_200_empty(req)
			})
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		// A 200 with no payload is NoPayload, not "a list of zero cards".
		assert_eq!(
			cam.get_hdd_info_list().await.expect("ok"),
			HddInfoAnswer::NoPayload
		);
	}

	#[tokio::test]
	async fn hdd_info_list_200_without_carrier_is_not_zero_volumes() {
		let cam = camera_replying_to(
			MSG_ID_GET_HDD_INFO_LIST,
			r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<VersionInfo><name>other</name></VersionInfo>
</body>"#,
		)
		.await;
		assert_eq!(
			cam.get_hdd_info_list().await.expect("ok"),
			HddInfoAnswer::NoCarrier
		);
	}

	#[tokio::test]
	async fn hdd_info_list_non_200_is_service_unavailable() {
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_HDD_INFO_LIST)
			.reply_with(|req| reply_err_code(req, 400))
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let err = cam.get_hdd_info_list().await.expect_err("400 must err");
		assert!(matches!(
			err,
			Error::CameraServiceUnavailable { code: 400, .. }
		));
	}

	#[tokio::test]
	async fn day_records_request_matches_capture() {
		// One channel, September 2026: the captured request shape, field for
		// field, header channel staying session-level and no Extension.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_DAY_RECORDS)
			.reply_with(|req| {
				assert!(
					matches!(
						&req.body,
						BcBody::ModernMsg(ModernMsg {
							extension: None,
							..
						})
					),
					"142 carries no Extension"
				);
				let xml = inspect_xml(req);
				let dr = xml.day_records.as_ref().expect("DayRecords body");
				assert_eq!(dr.version, "1.1");
				let start = dr.start_time.as_ref().expect("startTime");
				assert_eq!(
					(
						start.year,
						start.month,
						start.day,
						start.hour,
						start.minute,
						start.second
					),
					(Some(2026), Some(9), Some(1), Some(0), Some(0), Some(0))
				);
				let end = dr.end_time.as_ref().expect("endTime");
				assert_eq!(end.day, Some(30));
				assert_eq!(
					(end.hour, end.minute, end.second),
					(Some(23), Some(59), Some(59))
				);
				assert_eq!(dr.list.records.len(), 1);
				let rec = &dr.list.records[0];
				assert_eq!(rec.index, Some(0));
				assert_eq!(rec.channel_id, Some(0));
				assert_eq!(rec.uid.as_deref(), Some("9527000STANDALON"));
				assert!(rec.day_types.is_none(), "a request carries no dayTypeList");
				reply_200_empty(req)
			})
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let ask = [DayRecordsChannel {
			channel: 0,
			uid: "9527000STANDALON",
		}];
		// reply_200_empty has no DayRecords → the request assertions above
		// are the test; this only proves the call reaches the wire.
		let err = cam
			.get_day_records(2026, 9, &ask)
			.await
			.expect_err("no carrier");
		assert!(matches!(err, Error::UnintelligibleReply { .. }));
	}

	#[tokio::test]
	async fn day_records_batch_answers_pair_by_index() {
		// The hub batch capture, trimmed: three channels, ascending dayType
		// indexes, zero-based on the wire.
		let reply = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<DayRecords version="1.1">
<startTime><year>2026</year><month>9</month><day>1</day><hour>0</hour><minute>0</minute><second>0</second></startTime>
<endTime><year>2026</year><month>9</month><day>30</day><hour>23</hour><minute>59</minute><second>59</second></endTime>
<DayRecordList>
<DayRecord>
<index>0</index>
<channelId>0</channelId>
<dayTypeList>
<dayType><index>0</index><type>normal</type></dayType>
<dayType><index>1</index><type>normal</type></dayType>
</dayTypeList>
</DayRecord>
<DayRecord>
<index>1</index>
<channelId>1</channelId>
<dayTypeList />
</DayRecord>
<DayRecord>
<index>2</index>
<channelId>3</channelId>
<dayTypeList>
<dayType><index>11</index><type>motion</type></dayType>
</dayTypeList>
</DayRecord>
</DayRecordList>
</DayRecords>
</body>"#;
		let cam = camera_replying_to(MSG_ID_GET_DAY_RECORDS, reply).await;
		let ask = [
			DayRecordsChannel {
				channel: 0,
				uid: "9527000HUBCHILD0",
			},
			DayRecordsChannel {
				channel: 1,
				uid: "9527000HUBCHILD1",
			},
			DayRecordsChannel {
				channel: 3,
				uid: "9527000HUBCHILD3",
			},
		];
		let days = cam.get_day_records(2026, 9, &ask).await.expect("ok");
		assert_eq!(days.len(), 3);
		assert_eq!(days[0].index, 0);
		assert_eq!(days[0].channel_id, Some(0));
		// Wire index 0 = day 1 of the month.
		assert_eq!(days[0].days.as_deref().expect("list")[0].day, 1);
		assert_eq!(days[0].days.as_deref().expect("list")[1].day, 2);
		// An empty month is Some(empty), the captured `<dayTypeList/>`.
		assert_eq!(days[1].days.as_deref(), Some(&[][..]));
		// A second vocabulary value passes through un-renamed.
		assert_eq!(days[2].days.as_deref().expect("list")[0].kind, "motion");
		assert_eq!(days[2].days.as_deref().expect("list")[0].day, 12);
	}

	#[tokio::test]
	async fn day_records_uid_selects_channel_on_hub() {
		// The uid-selects capture: request channel 1 with channel 0's uid is
		// answered with channelId 1 as echoed... verified live as "the uid
		// won". The reader must surface the echoed channelId, not assume the
		// requested one.
		let reply = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<DayRecords version="1.1">
<startTime><year>2026</year><month>9</month><day>1</day><hour>0</hour><minute>0</minute><second>0</second></startTime>
<endTime><year>2026</year><month>9</month><day>30</day><hour>23</hour><minute>59</minute><second>59</second></endTime>
<DayRecordList>
<DayRecord>
<index>0</index>
<channelId>1</channelId>
<dayTypeList><dayType><index>5</index><type>normal</type></dayType></dayTypeList>
</DayRecord>
</DayRecordList>
</DayRecords>
</body>"#;
		let cam = camera_replying_to(MSG_ID_GET_DAY_RECORDS, reply).await;
		let ask = [DayRecordsChannel {
			channel: 1,
			uid: "9527000HUBCHILD0",
		}];
		let days = cam.get_day_records(2026, 9, &ask).await.expect("ok");
		assert_eq!(days[0].channel_id, Some(1));
	}

	#[tokio::test]
	async fn day_records_reply_count_mismatch_is_unintelligible() {
		let reply = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<DayRecords version="1.1">
<DayRecordList>
<DayRecord>
<index>0</index>
<channelId>0</channelId>
<dayTypeList />
</DayRecord>
</DayRecordList>
</DayRecords>
</body>"#;
		let cam = camera_replying_to(MSG_ID_GET_DAY_RECORDS, reply).await;
		let ask = [
			DayRecordsChannel {
				channel: 0,
				uid: "A",
			},
			DayRecordsChannel {
				channel: 1,
				uid: "B",
			},
		];
		let err = cam
			.get_day_records(2026, 9, &ask)
			.await
			.expect_err("two asked, one answered");
		assert!(matches!(err, Error::UnintelligibleReply { .. }));
	}

	#[tokio::test]
	async fn day_records_validates_before_touching_the_wire() {
		// An empty mock has no scripted reply: reaching the wire would hang
		// or error as a connection problem, not as Usage.
		let mock = MockConnection::new().build().await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let ask = [DayRecordsChannel {
			channel: 0,
			uid: "X",
		}];
		for (y, m, ch) in [
			(1969u16, 9u8, &ask[..]),
			(2026, 0, &ask[..]),
			(2026, 13, &ask[..]),
			(2026, 9, &[][..]),
		] {
			let err = cam
				.get_day_records(y, m, ch)
				.await
				.expect_err("must refuse locally");
			assert!(matches!(err, Error::Usage(_)), "got {err:?}");
		}
		let blank = [DayRecordsChannel {
			channel: 0,
			uid: "",
		}];
		assert!(matches!(
			cam.get_day_records(2026, 9, &blank).await,
			Err(Error::Usage(_))
		));
	}

	#[test]
	fn days_in_month_matches_the_capture_windows() {
		assert_eq!(days_in_month(2026, 9), 30);
		assert_eq!(days_in_month(2026, 8), 31);
		assert_eq!(days_in_month(2024, 2), 29);
		assert_eq!(days_in_month(2026, 2), 28);
		assert_eq!(days_in_month(2000, 2), 29);
		assert_eq!(days_in_month(1900, 2), 28);
	}

	#[tokio::test]
	async fn channel_version_sends_captured_extension_and_parses_reply() {
		let reply = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<VersionInfo version="1.1">
<channelId>0</channelId>
<name>Camera 0</name>
<type>Argus 3E</type>
<serialNumber>000000000000000</serialNumber>
<buildDay>build 24060675</buildDay>
<hardwareVersion>BIPC_NT1BNO23MPW3C10H</hardwareVersion>
<cfgVersion>v3.0.0.0</cfgVersion>
<firmwareVersion>v3.0.0.3623_24060675</firmwareVersion>
<detail>BIPC_NT1BNO23MPW3C10HS26E0WB110</detail>
<IEClient>IEClient</IEClient>
<cc3200Version>0528_513_5268</cc3200Version>
<spVersion></spVersion>
<pakSuffix>pak</pakSuffix>
<helpVersion>blackPointsLevel=0</helpVersion>
</VersionInfo>
</body>"#;
		let capture = reply;
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_CHANNEL_VERSION)
			.reply_with(move |req| {
				// The captured request Extension: channelId 0 + chnType 0.
				match &req.body {
					BcBody::ModernMsg(ModernMsg {
						extension:
							Some(Extension {
								channel_id,
								chn_type,
								..
							}),
						payload,
						..
					}) => {
						assert_eq!(*channel_id, Some(0));
						assert_eq!(*chn_type, Some(0));
						assert!(payload.is_none(), "318 request carries no body");
					}
					other => panic!("expected modern msg with extension, got {other:?}"),
				}
				// The reply is the capture itself, run through the real
				// deserializer — the same path a camera's bytes take.
				let parsed = BcXml::try_parse(capture.as_bytes()).expect("318 capture parses");
				reply_200_xml(req, parsed)
			})
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let info = cam.channel_version(0, 0).await.expect("ok");
		assert_eq!(info.channel_id, Some(0));
		assert_eq!(info.name, "Camera 0");
		assert_eq!(info.model.as_deref(), Some("Argus 3E"));
		assert_eq!(info.firmwareVersion, "v3.0.0.3623_24060675");
		assert_eq!(info.pak_suffix.as_deref(), Some("pak"));
		// The empty <spVersion></spVersion> stays distinguishable from
		// absent.
		assert_eq!(info.sp_version.as_deref(), Some(""));
	}

	#[tokio::test]
	async fn channel_version_non_200_is_service_unavailable() {
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_CHANNEL_VERSION)
			.reply_with(|req| reply_err_code(req, 400))
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let err = cam.channel_version(0, 0).await.expect_err("400 must err");
		assert!(matches!(
			err,
			Error::CameraServiceUnavailable { code: 400, .. }
		));
	}

	#[tokio::test]
	async fn channel_version_missing_block_is_unintelligible() {
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_GET_CHANNEL_VERSION)
			.reply_with(|req| reply_200_xml(req, BcXml::default()))
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let err = cam.channel_version(0, 0).await.expect_err("no block");
		assert!(matches!(err, Error::UnintelligibleReply { .. }));
	}
}
