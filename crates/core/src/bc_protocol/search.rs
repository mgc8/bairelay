//! Search-by-handle reads: msg 272/273/274 `<findAlarmVideo>` (the alarm
//! windows inside a camera's recordings) and msg 516/517/518 `<findEventLog>`
//! (the hub's cross-channel event list).
//!
//! Both families are the same three-step dance — **open** (get a handle),
//! **get** (page rows out until `bFinished`), **close** (release the handle).
//! The handle is closed on every exit path that reached the open, including
//! a page that failed: a leaked handle costs the camera a search slot.
//!
//! Provenance, because none of this has been seen on bairelay's own field
//! camera yet — request and reply shapes are captures of official-app
//! traffic (2026-09, the reference fixture set), and the paging rules are
//! the reference client's measured behaviour:
//!
//! - **272/273/274** — captured on a standalone E1 Outdoor PoE (day 20
//!   September: 387 windows over 167 files, 30-row pages with `bFinished`
//!   0 and a 27-row last page with `bFinished` 1) and on a Home Hub child
//!   (one 29-row page, `bFinished` 1). CAPTURE both directions. These are
//!   the first search commands whose Extension the captures carry: the
//!   header `channelId` is a session counter, and the **Extension** names
//!   the channel (live-verified for msg 14/15/16, and the captures here
//!   show the same Extension on all three ids). The body repeats the
//!   channel and names the `<uid>`.
//! - **516/517/518** — captured on a Home Hub (the open answered
//!   `<handle>0</handle><maxEventCount>60</maxEventCount>`; rows carry
//!   `uid` + `logicChn` per event). CAPTURE both directions. No Extension
//!   on any of the three. A **standalone** camera answers the open with an
//!   empty body — measured — and this reader reports that as
//!   [`Error::Other`], rather than returning an empty list and letting a
//!   camera that cannot answer look like a camera with nothing to say.
//!
//! The two behaviours no spec mentions, both measured on live devices:
//!
//! - **272 answers one camera-local day.** A window spanning two days
//!   silently answers with the START day's rows only. The wire shape cannot
//!   say "clamped", so this core validates the rule instead: start and end
//!   must be the same calendar day, or the call is [`Error::Usage`] before
//!   the camera is touched. A wider range is the caller's loop, one call
//!   per day.
//! - **516 must be written backwards.** The app sends the later instant as
//!   `<startTime>` and the earlier as `<endTime>`; the same window written
//!   forwards answered zero rows in 191 ms. The API takes the window in
//!   reading order and swaps it internally.
//!
//! Like msg 102/142/318 in [`storage`](super::storage), all of this is
//! core-level: the driver trait, MQTT and the CLI stay untouched until
//! these reads have been seen on real cameras through this code.

use super::{BcCamera, Error, Result};
use crate::bc::{model::*, xml::*};

#[cfg(test)]
use crate::bc_protocol::connection::mock::{
	reply_200_empty, reply_200_xml, reply_err_code, MockConnection,
};

/// The CSV of alarm types the official app sends when opening a
/// `<findAlarmVideo>` search — 17 types, separated by a comma **and a
/// space**. Reproduced verbatim rather than tidied: a narrower list
/// silently answers with fewer windows.
pub const DEFAULT_ALARM_VIDEO_TYPES: &str = "md, pir, other, package, io, people, face, vehicle, dog_cat, visitor, cry, crossline, intrude, loitering, legacy, loss, answer";

/// The `<eventAlarmType>` items the app sends beside that CSV. Note it is
/// **not the same set**: it drops `package` and adds `nonmotorveh`,
/// `tamper` and `lmsg` — 19 items against the CSV's 17. Verbatim.
pub const DEFAULT_ALARM_VIDEO_EVENT_TYPES: [&str; 19] = [
	"md",
	"pir",
	"other",
	"io",
	"people",
	"face",
	"vehicle",
	"dog_cat",
	"visitor",
	"cry",
	"crossline",
	"intrude",
	"loitering",
	"legacy",
	"loss",
	"answer",
	"nonmotorveh",
	"tamper",
	"lmsg",
];

/// The CSV of alarm types the app sends when opening a `<findEventLog>`
/// search — six types, **no** spaces (the captures separate with commas
/// only; the alarm-video CSV above is the one with spaces).
pub const DEFAULT_EVENT_LOG_TYPES: &str = "md,people,vehicle,dog_cat,visitor,package";

/// The `<eventAlarmType>` items the app sends beside it: the same six
/// types in a different order (`package` second rather than last). Verbatim.
pub const DEFAULT_EVENT_LOG_EVENT_TYPES: [&str; 6] =
	["md", "package", "people", "vehicle", "dog_cat", "visitor"];

/// Rows asked for per 517 page when the open's answer is not used — the
/// number the hub itself answered its open with.
const DEFAULT_EVENT_LOG_PAGE_SIZE: u32 = 60;

/// Safety bound on the paging loop. A busy standalone day needed 145 pages,
/// so it must be generous; it exists because a firmware that never sets
/// `bFinished` must not spin forever.
const MAX_SEARCH_PAGES: usize = 400;

/// One `<findAlarmVideo>` search, in the shape the 272 open wants.
#[derive(Debug, Clone)]
pub struct AlarmVideoSearch<'a> {
	/// Logical channel to search (0 on a standalone camera). Carried in both
	/// the Extension and the body, exactly as the captures do.
	pub channel: u8,
	/// The device UID. Every captured request carried one; on a hub it is
	/// what selects the child.
	pub uid: &'a str,
	/// First instant of the window, in the **camera's own wall clock**.
	pub start: &'a BcDateTime,
	/// Last instant of the window. Must fall on the same calendar day as
	/// `start` — see the module docs for why this is validated, not clamped.
	pub end: &'a BcDateTime,
	/// `<logicChnBitmap>`: which logical channels of the device. `None`
	/// sends the captures' `255` (every channel).
	pub logic_chn_bitmap: Option<u32>,
	/// `<streamType>` — numeric here, and it **selects the file set**: the
	/// captures' `0` answered the main-stream file names, `1` answers the
	/// sub-stream ones. `None` sends `0`, what the app sends.
	pub stream_type: Option<u8>,
	/// `<notSearchVideo>`. `None` sends the captures' `0`.
	pub not_search_video: Option<u8>,
	/// `<alarmType>` CSV. `None` sends [`DEFAULT_ALARM_VIDEO_TYPES`].
	pub alarm_types: Option<&'a str>,
	/// `<eventAlarmType>` items. `None` sends
	/// [`DEFAULT_ALARM_VIDEO_EVENT_TYPES`]; `Some(&[])` omits the block.
	pub event_alarm_types: Option<&'a [&'a str]>,
}

/// One alarm window inside a recording file, from one `<alarmVideo>` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmVideoWindow {
	/// The recording file this window lives inside — the join key with the
	/// msg 14/15/16 file listing.
	pub file_name: String,
	/// Alarm class, verbatim. An **open vocabulary**: `md`, `people`,
	/// `dog_cat`, `other` and more have been observed; never enumerated.
	pub alarm_type: String,
	/// `alarm_type` split on commas and trimmed. One entry in every captured
	/// row; a comma list is modelled because the wire allows one.
	pub alarm_types: Vec<String>,
	/// Whether the file is encrypted.
	pub encrypted: bool,
	/// `<fileId>` — present but empty in every captured row, so it is
	/// relayed only when a camera actually fills it.
	pub file_id: Option<String>,
	/// Window start, wall-clock parts as the camera wrote them.
	pub start_time: Option<BcDateTime>,
	/// Window end.
	pub end_time: Option<BcDateTime>,
	/// The child the window belongs to — hub answers are cross-device; the
	/// standalone captures carry no per-row `uid`.
	pub uid: Option<String>,
	/// Logical channel inside that child (0 on every captured row).
	pub logic_chn: Option<u8>,
	/// Whether a recording file backs this event. Often false — an event is
	/// not a promise of a clip.
	pub has_rec_file: Option<bool>,
	/// Whether the backing file has been deleted.
	pub deleted: Option<bool>,
}

/// One child named in a `<findEventLog>` search.
#[derive(Debug, Clone)]
pub struct EventLogDevice<'a> {
	/// The child's UID, as the hub's channel push named it.
	pub uid: &'a str,
	/// `<logicChnBitmap>` for this child. `None` sends the captures' `3`.
	pub logic_chn_bitmap: Option<u32>,
}

/// One `<findEventLog>` search. The window is given in **reading order**
/// and written to the wire backwards, as the firmware requires.
#[derive(Debug, Clone)]
pub struct EventLogSearch<'a> {
	/// Earlier end of the window, camera wall clock.
	pub start: &'a BcDateTime,
	/// Later end of the window, camera wall clock.
	pub end: &'a BcDateTime,
	/// The children to search. Channel selection travels **as this list**,
	/// not through `chn_bits` — measured: `chnbits: 3` changed nothing,
	/// while dropping to one device changed 59 events into 10 from that
	/// child.
	pub devices: &'a [EventLogDevice<'a>],
	/// `<logTypeBits>`. `None` sends the captures' `1`.
	pub log_type_bits: Option<u32>,
	/// `<notSearchVideo>`. `None` sends the captures' `1`.
	pub not_search_video: Option<u8>,
	/// `<onlySearchCluster>`. `None` sends the captures' `0`.
	pub only_search_cluster: Option<u8>,
	/// `<desc>`. `None` sends the captures' `0`. It is **not** what orders
	/// the rows: the backwards window does, newest first.
	pub desc: Option<u8>,
	/// `<chnbits>`. `None` sends the captures' `0`.
	pub chn_bits: Option<u32>,
	/// `<alarmType>` CSV. `None` sends [`DEFAULT_EVENT_LOG_TYPES`].
	pub alarm_types: Option<&'a str>,
	/// `<eventAlarmType>` items. `None` sends
	/// [`DEFAULT_EVENT_LOG_EVENT_TYPES`]; `Some(&[])` omits the block.
	pub event_alarm_types: Option<&'a [&'a str]>,
	/// Rows asked for per page. `None` uses the number the open answered
	/// with (`maxEventCount`), which is what the app does.
	pub max_event_count: Option<u32>,
}

/// One row of the hub's event log, from one `<eventLog>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLogEntry {
	/// The child this event belongs to.
	pub uid: Option<String>,
	/// Logical channel inside that child.
	pub logic_chn: Option<u8>,
	/// Whether a recording file backs the event. Frequently false — 515 of
	/// 1 886 captured events had no file.
	pub has_rec_file: Option<bool>,
	/// Whether the backing file is encrypted.
	pub encrypted: Option<bool>,
	/// Whether the backing file has been deleted.
	pub deleted: Option<bool>,
	/// Alarm class, verbatim — open vocabulary.
	pub alarm_type: String,
	/// Event start, camera wall clock.
	pub start_time: Option<BcDateTime>,
	/// Event end.
	pub end_time: Option<BcDateTime>,
}

/// Validate one wall-clock instant before it goes on the wire. The camera
/// silently misbehaves on impossible dates (a day past the month's last
/// answers the wrong window), and the captures' ranges are the bound.
fn check_wall_clock(where_str: &str, t: &BcDateTime) -> Result<()> {
	if t.year.is_none() || t.month.is_none() || t.day.is_none() {
		return Err(Error::Usage(format!(
			"{where_str}: year, month and day must all be given"
		)));
	}
	let year = t.year.unwrap_or(0);
	if !(1970..=9999).contains(&year) {
		return Err(Error::Usage(format!(
			"{where_str}: year {year} is outside 1970-9999"
		)));
	}
	let month = t.month.unwrap_or(0);
	if !(1..=12).contains(&month) {
		return Err(Error::Usage(format!(
			"{where_str}: month {month} is not 1-12"
		)));
	}
	let day = t.day.unwrap_or(0);
	let last = super::storage::days_in_month(year, month);
	if day == 0 || day > last {
		return Err(Error::Usage(format!(
			"{where_str}: day {day} is outside 1-{last} for {year}-{month:02}"
		)));
	}
	for (name, value, max) in [
		("hour", t.hour, 23u8),
		("minute", t.minute, 59),
		("second", t.second, 59),
	] {
		let v = value.unwrap_or(0);
		if v > max {
			return Err(Error::Usage(format!(
				"{where_str}: {name} {v} is outside 0-{max}"
			)));
		}
	}
	Ok(())
}

/// Reject text that would not survive an XML element, before the camera is
/// contacted. `quick_xml` escapes on the way out, but a UID or type list
/// containing markup is a caller bug, and the captures only ever carry
/// alphanumeric UIDs and a short token vocabulary.
fn check_text(where_str: &str, value: &str) -> Result<()> {
	if value.is_empty() {
		return Err(Error::Usage(format!("{where_str} must not be empty")));
	}
	if value
		.chars()
		.any(|c| c == '<' || c == '>' || (c as u32) < 0x20)
	{
		return Err(Error::Usage(format!(
			"{where_str} contains '<', '>' or a control character: {value:?}"
		)));
	}
	Ok(())
}

impl BcCamera {
	/// Msgs 272 → 273 → 274: the alarm windows inside one camera's
	/// recordings, for one camera-local day.
	///
	/// This is not a second file listing. The msg 14/15/16 search answers
	/// with **files**; this answers with the alarm windows **inside** those
	/// files, each with its own class and its own start/end. Join the two on
	/// `AlarmVideoWindow::file_name`.
	///
	/// `start` and `end` must share a calendar day (the firmware answers a
	/// wider window with the start day only, silently). Every argument is
	/// validated locally before the camera is contacted — the same argument
	/// that keeps 142 from waking a battery camera for a refused month.
	///
	/// The handle is closed even when a page fails; a close that itself
	/// fails is swallowed, leaving the handle to the firmware's own reaper
	/// rather than masking the error that brought us here.
	pub async fn search_alarm_videos(
		&self,
		params: &AlarmVideoSearch<'_>,
	) -> Result<Vec<AlarmVideoWindow>> {
		// ---- local validation, before any wake-up ----
		check_text("findAlarmVideo: uid", params.uid)?;
		check_wall_clock("findAlarmVideo: start", params.start)?;
		check_wall_clock("findAlarmVideo: end", params.end)?;
		if (params.start.year, params.start.month, params.start.day)
			!= (params.end.year, params.end.month, params.end.day)
		{
			return Err(Error::Usage(
				"findAlarmVideo: the search window must lie within one calendar day — \
				 the firmware answers a wider one with the start day only"
					.to_string(),
			));
		}
		if let Some(csv) = params.alarm_types {
			check_text("findAlarmVideo: alarm types", csv)?;
		}
		if let Some(types) = params.event_alarm_types {
			for t in types {
				check_text("findAlarmVideo: event alarm type", t)?;
			}
		}

		let connection = self.get_connection();
		// Not cloned anywhere: Bc::new consumes it, so every message builds
		// its own — cheaper to read than a Clone derive the wire never needs.
		let ext = || Extension {
			version: xml_ver(),
			channel_id: Some(params.channel),
			..Default::default()
		};

		// ---- 272: open ----
		let file_handle = {
			let msg_num = self.new_message_num();
			let mut sub = connection
				.subscribe(MSG_ID_FIND_ALARM_VIDEO_OPEN, msg_num)
				.await?;
			let open = Bc::new(
				BcMeta {
					msg_id: MSG_ID_FIND_ALARM_VIDEO_OPEN,
					// The header channel is a session counter in every
					// capture; the Extension carries the target.
					channel_id: self.channel_id,
					msg_num,
					response_code: 0,
					stream_type: 0,
					class: 0x6414,
				},
				Some(ext()),
				Some(BcPayloads::BcXml(BcXml {
					find_alarm_video: Some(Box::new(FindAlarmVideo {
						version: xml_ver(),
						channel_id: Some(params.channel),
						uid: Some(params.uid.to_string()),
						logic_chn_bitmap: Some(params.logic_chn_bitmap.unwrap_or(255)),
						stream_type: Some(params.stream_type.unwrap_or(0)),
						not_search_video: Some(params.not_search_video.unwrap_or(0)),
						start_time: Some(params.start.clone()),
						end_time: Some(params.end.clone()),
						alarm_type: Some(
							params
								.alarm_types
								.unwrap_or(DEFAULT_ALARM_VIDEO_TYPES)
								.to_string(),
						),
						event_alarm_types: Some(event_alarm_types(
							params
								.event_alarm_types
								.unwrap_or(&DEFAULT_ALARM_VIDEO_EVENT_TYPES),
						)),
						file_handle: None,
					})),
					..Default::default()
				})),
			);
			sub.send(open).await?;
			let msg = sub.recv().await?;
			if msg.meta.response_code != 200 {
				return Err(Error::CameraServiceUnavailable {
					id: msg.meta.msg_id,
					code: msg.meta.response_code,
				});
			}
			// Bind the boxed block, then reach into it OUTSIDE the match: msg
			// is owned here, so `file_handle` copies cleanly off the box, and
			// the borrow ends before the UnintelligibleReply arm moves msg.
			let opened = match &msg.body {
				BcBody::ModernMsg(ModernMsg {
					payload:
						Some(BcPayloads::BcXml(BcXml {
							find_alarm_video: Some(boxed),
							..
						})),
					..
				}) => boxed.file_handle,
				_ => None,
			};
			match opened {
				Some(handle) => handle,
				None => {
					// An empty or shapeless body is what an unsupported
					// firmware answers; it must not read as "handle 0".
					return Err(Error::UnintelligibleReply {
						reply: std::sync::Arc::new(msg),
						why: "Expected a <findAlarmVideo> open reply carrying <fileHandle> but none was received",
					});
				}
			}
		};

		// The get/close body: byte-identical in the captures (channelId +
		// fileHandle under the same tag).
		let page_body = || {
			BcPayloads::BcXml(BcXml {
				find_alarm_video: Some(Box::new(FindAlarmVideo {
					version: xml_ver(),
					channel_id: Some(params.channel),
					file_handle: Some(file_handle),
					uid: None,
					logic_chn_bitmap: None,
					stream_type: None,
					not_search_video: None,
					start_time: None,
					end_time: None,
					alarm_type: None,
					event_alarm_types: None,
				})),
				..Default::default()
			})
		};

		let mut windows = Vec::new();
		let outcome = async {
			for _ in 0..MAX_SEARCH_PAGES {
				let msg_num = self.new_message_num();
				let mut sub = connection
					.subscribe(MSG_ID_FIND_ALARM_VIDEO_GET, msg_num)
					.await?;
				let get = Bc::new(
					BcMeta {
						msg_id: MSG_ID_FIND_ALARM_VIDEO_GET,
						channel_id: self.channel_id,
						msg_num,
						response_code: 0,
						stream_type: 0,
						class: 0x6414,
					},
					Some(ext()),
					Some(page_body()),
				);
				sub.send(get).await?;
				let msg = sub.recv().await?;
				if msg.meta.response_code != 200 {
					return Err(Error::CameraServiceUnavailable {
						id: msg.meta.msg_id,
						code: msg.meta.response_code,
					});
				}
				let page = match &msg.body {
					BcBody::ModernMsg(ModernMsg {
						payload:
							Some(BcPayloads::BcXml(BcXml {
								alarm_video_info: Some(info),
								..
							})),
						..
					}) => info,
					_ => {
						return Err(Error::UnintelligibleReply {
							reply: std::sync::Arc::new(msg),
							why: "Expected an <alarmVideoInfo> page but the reply carried none",
						})
					}
				};
				let rows = page.list.rows.len();
				windows.extend(page.list.rows.iter().map(alarm_window));
				// Only an explicit `bFinished` 1 ends the search. It was
				// present on every captured page, so an absent flag on a
				// page that still carries rows means a firmware this core
				// has not seen: stop on the first empty page rather than
				// guessing a page size, and let the bound stop a spin.
				if page.finished == Some(1) {
					break;
				}
				if page.finished.is_none() && rows == 0 {
					break;
				}
			}
			Ok::<(), Error>(())
		}
		.await;

		// ---- 274: close, always ----
		// Fire-and-forget like `logout`: waiting on a close reply would
		// block on firmware that answers the close with nothing, and a
		// failed close has nothing to tell the caller that the page result
		// does not already say better.
		{
			let msg_num = self.new_message_num();
			let sub = connection
				.subscribe(MSG_ID_FIND_ALARM_VIDEO_CLOSE, msg_num)
				.await?;
			let close = Bc::new(
				BcMeta {
					msg_id: MSG_ID_FIND_ALARM_VIDEO_CLOSE,
					channel_id: self.channel_id,
					msg_num,
					response_code: 0,
					stream_type: 0,
					class: 0x6414,
				},
				Some(ext()),
				Some(page_body()),
			);
			let _ = sub.send(close).await;
		}

		outcome?;
		Ok(windows)
	}

	/// Msgs 516 → 517 → 518: the hub's cross-channel event list, one search
	/// naming every child at once.
	///
	/// The window is given in reading order (`start` earlier than `end`) and
	/// sent **backwards**, because that is what the firmware needs: the same
	/// window written forwards answered zero rows. Rows come back newest
	/// first.
	///
	/// A **standalone** camera answers the open with an empty body. That is
	/// reported as [`Error::Other`] — a camera that cannot answer must not
	/// look like a camera with nothing to say. (An empty list here would be
	/// indistinguishable from a quiet two days.)
	///
	/// Rows are returned exactly as the hub answered them, including any
	/// duplicates at a page boundary (the device repeated 5 rows across ~32
	/// pages on a 1 886-event pass). Deduplicating on
	/// `(uid, logic_chn, start_time, alarm_type)` is the caller's policy,
	/// not this reader's.
	pub async fn search_event_log(
		&self,
		params: &EventLogSearch<'_>,
	) -> Result<Vec<EventLogEntry>> {
		// ---- local validation ----
		if params.devices.is_empty() {
			return Err(Error::Usage(
				"findEventLog: at least one device (uid) must be named".to_string(),
			));
		}
		for d in params.devices {
			check_text("findEventLog: device uid", d.uid)?;
		}
		check_wall_clock("findEventLog: start", params.start)?;
		check_wall_clock("findEventLog: end", params.end)?;
		if let Some(csv) = params.alarm_types {
			check_text("findEventLog: alarm types", csv)?;
		}
		if let Some(types) = params.event_alarm_types {
			for t in types {
				check_text("findEventLog: event alarm type", t)?;
			}
		}

		let connection = self.get_connection();

		// ---- 516: open, window backwards ----
		let (handle, page_answer) = {
			let msg_num = self.new_message_num();
			let mut sub = connection
				.subscribe(MSG_ID_FIND_EVENT_LOG_OPEN, msg_num)
				.await?;
			let open = Bc::new_from_xml(
				BcMeta {
					msg_id: MSG_ID_FIND_EVENT_LOG_OPEN,
					channel_id: self.channel_id,
					msg_num,
					response_code: 0,
					stream_type: 0,
					class: 0x6414,
				},
				BcXml {
					find_event_log: Some(Box::new(FindEventLog {
						version: xml_ver(),
						log_type_bits: Some(params.log_type_bits.unwrap_or(1)),
						not_search_video: Some(params.not_search_video.unwrap_or(1)),
						only_search_cluster: Some(params.only_search_cluster.unwrap_or(0)),
						desc: Some(params.desc.unwrap_or(0)),
						chn_bits: Some(params.chn_bits.unwrap_or(0)),
						alarm_type: Some(
							params
								.alarm_types
								.unwrap_or(DEFAULT_EVENT_LOG_TYPES)
								.to_string(),
						),
						event_alarm_types: Some(event_alarm_types(
							params
								.event_alarm_types
								.unwrap_or(&DEFAULT_EVENT_LOG_EVENT_TYPES),
						)),
						// Backwards, always. See the module docs.
						start_time: Some(params.end.clone()),
						end_time: Some(params.start.clone()),
						devices: Some(EventLogDeviceList {
							devices: params
								.devices
								.iter()
								.map(|d| EventLogDeviceInfo {
									uid: Some(d.uid.to_string()),
									logic_chn_bitmap: Some(d.logic_chn_bitmap.unwrap_or(3)),
								})
								.collect(),
						}),
						handle: None,
						max_event_count: None,
					})),
					..Default::default()
				},
			);
			sub.send(open).await?;
			let msg = sub.recv().await?;
			if msg.meta.response_code != 200 {
				return Err(Error::CameraServiceUnavailable {
					id: msg.meta.msg_id,
					code: msg.meta.response_code,
				});
			}
			let opened = match &msg.body {
				BcBody::ModernMsg(ModernMsg {
					payload:
						Some(BcPayloads::BcXml(BcXml {
							find_event_log: Some(boxed),
							..
						})),
					..
				}) => Some((boxed.handle, boxed.max_event_count)),
				_ => None,
			};
			match opened {
				Some((Some(handle), max_event_count)) => (handle, max_event_count),
				_ => {
					return Err(Error::Other(
						"findEventLog: this camera is not a hub — it answered the 516 open with no <findEventLog> handle (measured: standalone behaviour)",
					));
				}
			}
		};
		let page_size = params
			.max_event_count
			.or(page_answer)
			.unwrap_or(DEFAULT_EVENT_LOG_PAGE_SIZE);

		// The get body: the app pages with the handle the OPEN returned,
		// even though a page answer carries a different one (0 out, 1 back).
		let get_body = || BcXml {
			find_event_log: Some(Box::new(FindEventLog {
				version: xml_ver(),
				handle: Some(handle),
				max_event_count: Some(page_size),
				..Default::default()
			})),
			..Default::default()
		};

		let mut rows = Vec::new();
		let outcome = async {
			for _ in 0..MAX_SEARCH_PAGES {
				let msg_num = self.new_message_num();
				let mut sub = connection
					.subscribe(MSG_ID_FIND_EVENT_LOG_GET, msg_num)
					.await?;
				let get = Bc::new_from_xml(
					BcMeta {
						msg_id: MSG_ID_FIND_EVENT_LOG_GET,
						channel_id: self.channel_id,
						msg_num,
						response_code: 0,
						stream_type: 0,
						class: 0x6414,
					},
					get_body(),
				);
				sub.send(get).await?;
				let msg = sub.recv().await?;
				if msg.meta.response_code != 200 {
					return Err(Error::CameraServiceUnavailable {
						id: msg.meta.msg_id,
						code: msg.meta.response_code,
					});
				}
				let page = match &msg.body {
					BcBody::ModernMsg(ModernMsg {
						payload:
							Some(BcPayloads::BcXml(BcXml {
								event_log_info: Some(info),
								..
							})),
						..
					}) => info,
					_ => {
						return Err(Error::UnintelligibleReply {
							reply: std::sync::Arc::new(msg),
							why: "Expected an <eventLogInfo> page but the reply carried none",
						})
					}
				};
				let count = page.list.rows.len();
				rows.extend(page.list.rows.iter().map(event_row));
				if page.finished == Some(1) {
					break;
				}
				if page.finished.is_none() && count == 0 {
					break;
				}
			}
			Ok::<(), Error>(())
		}
		.await;

		// ---- 518: close, always ----
		{
			let msg_num = self.new_message_num();
			let sub = connection
				.subscribe(MSG_ID_FIND_EVENT_LOG_CLOSE, msg_num)
				.await?;
			let close = Bc::new_from_xml(
				BcMeta {
					msg_id: MSG_ID_FIND_EVENT_LOG_CLOSE,
					channel_id: self.channel_id,
					msg_num,
					response_code: 0,
					stream_type: 0,
					class: 0x6414,
				},
				BcXml {
					find_event_log: Some(Box::new(FindEventLog {
						version: xml_ver(),
						handle: Some(handle),
						..Default::default()
					})),
					..Default::default()
				},
			);
			let _ = sub.send(close).await;
		}

		outcome?;
		Ok(rows)
	}
}

/// Build the `<eventAlarmTypes>` wrapper from a token list.
fn event_alarm_types(types: &[&str]) -> EventAlarmTypes {
	EventAlarmTypes {
		types: types.iter().map(|t| t.to_string()).collect(),
	}
}

/// One `<alarmVideo>` row into its typed answer.
fn alarm_window(row: &AlarmVideoRow) -> AlarmVideoWindow {
	let alarm_type = row.alarm_type.clone().unwrap_or_default();
	AlarmVideoWindow {
		file_name: row.file_name.clone().unwrap_or_default(),
		alarm_types: alarm_type
			.split(',')
			.map(|t| t.trim().to_string())
			.filter(|t| !t.is_empty())
			.collect(),
		alarm_type,
		encrypted: row.encrypted == Some(1),
		file_id: row.file_id.clone().filter(|s| !s.is_empty()),
		start_time: row.start_time.clone(),
		end_time: row.end_time.clone(),
		uid: row.uid.clone(),
		logic_chn: row.logic_chn,
		has_rec_file: row.has_rec_file.map(|v| v == 1),
		deleted: row.deleted.map(|v| v == 1),
	}
}

/// One `<eventLog>` row into its typed answer.
fn event_row(row: &EventLogRow) -> EventLogEntry {
	EventLogEntry {
		uid: row.uid.clone(),
		logic_chn: row.logic_chn,
		has_rec_file: row.has_rec_file.map(|v| v == 1),
		encrypted: row.encrypted.map(|v| v == 1),
		deleted: row.deleted.map(|v| v == 1),
		alarm_type: row.alarm_type.clone().unwrap_or_default(),
		start_time: row.start_time.clone(),
		end_time: row.end_time.clone(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A camera-local day, `00:00:00` to `23:59:59`, as the captures write it.
	fn day(y: u16, m: u8, d: u8) -> (BcDateTime, BcDateTime) {
		(
			BcDateTime {
				year: Some(y),
				month: Some(m),
				day: Some(d),
				hour: Some(0),
				minute: Some(0),
				second: Some(0),
			},
			BcDateTime {
				year: Some(y),
				month: Some(m),
				day: Some(d),
				hour: Some(23),
				minute: Some(59),
				second: Some(59),
			},
		)
	}

	/// Two distinct instants, earlier first — the event-log window in
	/// reading order.
	fn window(y: u16, m: u8, d1: u8, d2: u8) -> (BcDateTime, BcDateTime) {
		(
			BcDateTime {
				year: Some(y),
				month: Some(m),
				day: Some(d1),
				hour: Some(0),
				minute: Some(0),
				second: Some(0),
			},
			BcDateTime {
				year: Some(y),
				month: Some(m),
				day: Some(d2),
				hour: Some(23),
				minute: Some(59),
				second: Some(59),
			},
		)
	}

	fn params<'a>(
		uid: &'a str,
		start: &'a BcDateTime,
		end: &'a BcDateTime,
	) -> AlarmVideoSearch<'a> {
		AlarmVideoSearch {
			channel: 0,
			uid,
			start,
			end,
			logic_chn_bitmap: None,
			stream_type: None,
			not_search_video: None,
			alarm_types: None,
			event_alarm_types: None,
		}
	}

	fn event_params<'a>(
		devices: &'a [EventLogDevice<'a>],
		start: &'a BcDateTime,
		end: &'a BcDateTime,
	) -> EventLogSearch<'a> {
		EventLogSearch {
			start,
			end,
			devices,
			log_type_bits: None,
			not_search_video: None,
			only_search_cluster: None,
			desc: None,
			chn_bits: None,
			alarm_types: None,
			event_alarm_types: None,
			max_event_count: None,
		}
	}

	// ---- fixtures: verbatim from the 2026-09 captures, trimmed to rows
	// that exercise every shape (standalone rows carry no uid/logicChn;
	// hub rows carry the full tail) ----

	const PAGE1: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<alarmVideoInfo version="1.1">
<channelId>0</channelId>
<fileHandle>2</fileHandle>
<bFinished>0</bFinished>
<alarmVideoList>
<alarmVideo>
<fileName>0120260920001819</fileName>
<bEncrypted>0</bEncrypted>
<alarmType>md</alarmType>
<fileId></fileId>
<startTime>
<year>2026</year>
<month>9</month>
<day>20</day>
<hour>0</hour>
<minute>18</minute>
<second>24</second>
</startTime>
<endTime>
<year>2026</year>
<month>9</month>
<day>20</day>
<hour>0</hour>
<minute>18</minute>
<second>34</second>
</endTime>
</alarmVideo>
<alarmVideo>
<fileName>0120260920004408</fileName>
<bEncrypted>0</bEncrypted>
<alarmType>people</alarmType>
<fileId>abc</fileId>
<startTime>
<year>2026</year>
<month>9</month>
<day>20</day>
<hour>0</hour>
<minute>44</minute>
<second>13</second>
</startTime>
</alarmVideo>
</alarmVideoList>
</alarmVideoInfo>
</body>"#;

	const PAGE_LAST: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<alarmVideoInfo version="1.1">
<channelId>0</channelId>
<fileHandle>2</fileHandle>
<bFinished>1</bFinished>
<alarmVideoList>
<alarmVideo>
<fileName>0120260916085143</fileName>
<uid>9527000HUBCHILD0</uid>
<logicChn>0</logicChn>
<bHasRecFile>1</bHasRecFile>
<bEncrypted>0</bEncrypted>
<bDeleted>0</bDeleted>
<alarmType>other</alarmType>
<fileId></fileId>
<startTime>
<year>2026</year>
<month>9</month>
<day>16</day>
<hour>8</hour>
<minute>51</minute>
<second>43</second>
</startTime>
<endTime>
<year>2026</year>
<month>9</month>
<day>16</day>
<hour>8</hour>
<minute>51</minute>
<second>43</second>
</endTime>
</alarmVideo>
</alarmVideoList>
</alarmVideoInfo>
</body>"#;

	const EVENTS: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<eventLogInfo version="1.1">
<handle>1</handle>
<bFinished>1</bFinished>
<eventLogList>
<eventLog>
<uid>9527000HUBCHILD1</uid>
<logicChn>0</logicChn>
<bHasRecFile>1</bHasRecFile>
<bEncrypted>0</bEncrypted>
<bDeleted>0</bDeleted>
<alarmType>people</alarmType>
<startTime>
<year>2026</year>
<month>9</month>
<day>10</day>
<hour>21</hour>
<minute>0</minute>
<second>2</second>
</startTime>
<endTime>
<year>2026</year>
<month>9</month>
<day>10</day>
<hour>21</hour>
<minute>0</minute>
<second>22</second>
</endTime>
</eventLog>
<eventLog>
<uid>9527000HUBCHILD1</uid>
<logicChn>0</logicChn>
<bHasRecFile>0</bHasRecFile>
<bEncrypted>0</bEncrypted>
<bDeleted>1</bDeleted>
<alarmType>md</alarmType>
<startTime>
<year>2026</year>
<month>9</month>
<day>9</day>
<hour>14</hour>
<minute>16</minute>
<second>42</second>
</startTime>
</eventLog>
</eventLogList>
</eventLogInfo>
</body>"#;

	/// A finished page with no rows — the shape for tests whose subject is
	/// the request, not the answer.
	const FINISHED_EMPTY: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<body>
<alarmVideoInfo version="1.1">
<channelId>0</channelId>
<fileHandle>7</fileHandle>
<bFinished>1</bFinished>
<alarmVideoList />
</alarmVideoInfo>
</body>"#;

	/// Parse one captured page exactly the way the connection parses wire
	/// bytes.
	fn xml_of(body: &str) -> BcXml {
		BcXml::try_parse(body.as_bytes())
			.unwrap_or_else(|e| panic!("fixture must parse: {e}\n{body}"))
	}

	#[test]
	fn open_request_xml_matches_the_capture() {
		// Same builder path search_alarm_videos uses, then compare the tags
		// the captured 272 request writes, in the captured order.
		let (start, end) = day(2026, 9, 20);
		let p = params("9527000STANDALON", &start, &end);
		let body = BcXml {
			find_alarm_video: Some(Box::new(FindAlarmVideo {
				version: xml_ver(),
				channel_id: Some(p.channel),
				uid: Some(p.uid.to_string()),
				logic_chn_bitmap: Some(255),
				stream_type: Some(0),
				not_search_video: Some(0),
				start_time: Some(start.clone()),
				end_time: Some(end.clone()),
				alarm_type: Some(DEFAULT_ALARM_VIDEO_TYPES.to_string()),
				event_alarm_types: Some(event_alarm_types(&DEFAULT_ALARM_VIDEO_EVENT_TYPES)),
				file_handle: None,
			})),
			..Default::default()
		};
		let xml = quick_xml::se::to_string(&body).unwrap();
		let expected = "<body><findAlarmVideo version=\"1.1\">\
		     <channelId>0</channelId>\
		     <uid>9527000STANDALON</uid>\
		     <logicChnBitmap>255</logicChnBitmap>\
		     <streamType>0</streamType>\
		     <notSearchVideo>0</notSearchVideo>\
		     <startTime><year>2026</year><month>9</month><day>20</day><hour>0</hour><minute>0</minute><second>0</second></startTime>\
		     <endTime><year>2026</year><month>9</month><day>20</day><hour>23</hour><minute>59</minute><second>59</second></endTime>\
		     <alarmType>md, pir, other, package, io, people, face, vehicle, dog_cat, visitor, cry, crossline, intrude, loitering, legacy, loss, answer</alarmType>\
		     <eventAlarmType><i>md</i><i>pir</i><i>other</i><i>io</i><i>people</i><i>face</i><i>vehicle</i><i>dog_cat</i><i>visitor</i><i>cry</i><i>crossline</i><i>intrude</i><i>loitering</i><i>legacy</i><i>loss</i><i>answer</i><i>nonmotorveh</i><i>tamper</i><i>lmsg</i></eventAlarmType>\
		     </findAlarmVideo></body>";
		assert_eq!(xml, expected);
	}

	#[test]
	fn page_request_xml_matches_the_capture() {
		// The 273/274 body: channelId + fileHandle, nothing else.
		let body = BcXml {
			find_alarm_video: Some(Box::new(FindAlarmVideo {
				version: xml_ver(),
				channel_id: Some(0),
				file_handle: Some(2),
				uid: None,
				logic_chn_bitmap: None,
				stream_type: None,
				not_search_video: None,
				start_time: None,
				end_time: None,
				alarm_type: None,
				event_alarm_types: None,
			})),
			..Default::default()
		};
		let xml = quick_xml::se::to_string(&body).unwrap();
		assert_eq!(
			xml,
			"<body><findAlarmVideo version=\"1.1\"><channelId>0</channelId><fileHandle>2</fileHandle></findAlarmVideo></body>"
		);
	}

	#[tokio::test]
	async fn alarm_search_pages_until_bfinished_and_closes() {
		// Script: 272 → handle 2, 273 page (bFinished 0), 273 last page
		// (bFinished 1), 274 close. The mock asserts each msg_id, so the
		// script itself proves the order and that the close is sent.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_OPEN)
			.reply_with(|req| {
				reply_200_xml(
					req,
					BcXml {
						find_alarm_video: Some(Box::new(FindAlarmVideo {
							version: xml_ver(),
							channel_id: Some(0),
							file_handle: Some(2),
							..Default::default()
						})),
						..Default::default()
					},
				)
			})
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_GET)
			.reply_with(|req| reply_200_xml(req, xml_of(PAGE1)))
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_GET)
			.reply_with(|req| reply_200_xml(req, xml_of(PAGE_LAST)))
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_CLOSE)
			.reply_with(reply_200_empty)
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (start, end) = day(2026, 9, 20);
		let rows = cam
			.search_alarm_videos(&params("9527000STANDALON", &start, &end))
			.await
			.expect("ok");
		assert_eq!(rows.len(), 3, "two rows then the last page's one");
		assert_eq!(rows[0].file_name, "0120260920001819");
		assert_eq!(rows[0].alarm_type, "md");
		assert_eq!(rows[0].alarm_types, vec!["md".to_string()]);
		assert!(!rows[0].encrypted);
		assert_eq!(rows[0].file_id, None, "an empty <fileId/> is not a file id");
		assert_eq!(
			rows[0].start_time.as_ref().unwrap().second,
			Some(24),
			"the wall-clock parts are relayed as written"
		);
		assert_eq!(rows[0].end_time.as_ref().unwrap().second, Some(34));
		assert_eq!(rows[1].file_id.as_deref(), Some("abc"));
		assert_eq!(
			rows[1].end_time, None,
			"a row whose <endTime> is absent stays None"
		);
		// The hub-shaped row: full tail.
		assert_eq!(rows[2].uid.as_deref(), Some("9527000HUBCHILD0"));
		assert_eq!(rows[2].logic_chn, Some(0));
		assert_eq!(rows[2].has_rec_file, Some(true));
		assert_eq!(rows[2].deleted, Some(false));
		assert_eq!(rows[2].alarm_type, "other");
	}

	#[tokio::test]
	async fn alarm_search_rejects_a_two_day_window_before_the_wire() {
		// No expectation at all: reaching the wire would trip the mock.
		let mock = MockConnection::new().build().await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (start, _) = day(2026, 9, 18);
		let (_, end) = day(2026, 9, 19);
		let err = cam
			.search_alarm_videos(&params("x", &start, &end))
			.await
			.expect_err("the firmware would silently drop the second day");
		assert!(
			matches!(err, Error::Usage(_)),
			"expected Usage, got {err:?}"
		);
	}

	#[tokio::test]
	async fn alarm_search_validates_text_before_the_wire() {
		let mock = MockConnection::new().build().await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (start, end) = day(2026, 9, 20);
		let err = cam
			.search_alarm_videos(&params("<script>x</script>", &start, &end))
			.await
			.expect_err("markup in a uid is a caller bug, not wire content");
		assert!(matches!(err, Error::Usage(_)), "got {err:?}");
	}

	#[test]
	fn event_log_open_request_xml_matches_the_capture() {
		// The captured 516 request: defaults, backwards window, devices
		// list — tag order included, because that is what the firmware
		// parses.
		let devices = [EventLogDevice {
			uid: "9527000HUBCHILD3",
			logic_chn_bitmap: None,
		}];
		let body = BcXml {
			find_event_log: Some(Box::new(FindEventLog {
				version: xml_ver(),
				log_type_bits: Some(1),
				not_search_video: Some(1),
				only_search_cluster: Some(0),
				desc: Some(0),
				chn_bits: Some(0),
				alarm_type: Some(DEFAULT_EVENT_LOG_TYPES.to_string()),
				event_alarm_types: Some(event_alarm_types(&DEFAULT_EVENT_LOG_EVENT_TYPES)),
				start_time: Some(BcDateTime {
					year: Some(2026),
					month: Some(9),
					day: Some(10),
					hour: Some(23),
					minute: Some(59),
					second: Some(59),
				}),
				end_time: Some(BcDateTime {
					year: Some(2026),
					month: Some(9),
					day: Some(8),
					hour: Some(0),
					minute: Some(0),
					second: Some(0),
				}),
				devices: Some(EventLogDeviceList {
					devices: devices
						.iter()
						.map(|d| EventLogDeviceInfo {
							uid: Some(d.uid.to_string()),
							logic_chn_bitmap: Some(3),
						})
						.collect(),
				}),
				handle: None,
				max_event_count: None,
			})),
			..Default::default()
		};
		let xml = quick_xml::se::to_string(&body).unwrap();
		let expected = "<body><findEventLog version=\"1.1\">\
		     <logTypeBits>1</logTypeBits>\
		     <notSearchVideo>1</notSearchVideo>\
		     <onlySearchCluster>0</onlySearchCluster>\
		     <desc>0</desc>\
		     <chnbits>0</chnbits>\
		     <alarmType>md,people,vehicle,dog_cat,visitor,package</alarmType>\
		     <eventAlarmType><i>md</i><i>package</i><i>people</i><i>vehicle</i><i>dog_cat</i><i>visitor</i></eventAlarmType>\
		     <startTime><year>2026</year><month>9</month><day>10</day><hour>23</hour><minute>59</minute><second>59</second></startTime>\
		     <endTime><year>2026</year><month>9</month><day>8</day><hour>0</hour><minute>0</minute><second>0</second></endTime>\
		     <devices><deviceInfo><uid>9527000HUBCHILD3</uid><logicChnBitmap>3</logicChnBitmap></deviceInfo></devices>\
		     </findEventLog></body>";
		assert_eq!(xml, expected);
	}

	#[tokio::test]
	async fn event_log_search_pages_and_closes() {
		// Script proves: open, one page, close — and (by asserting inside
		// the page reply below) nothing else.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_EVENT_LOG_OPEN)
			.reply_with(|req| {
				reply_200_xml(
					req,
					BcXml {
						find_event_log: Some(Box::new(FindEventLog {
							version: xml_ver(),
							handle: Some(0),
							max_event_count: Some(60),
							..Default::default()
						})),
						..Default::default()
					},
				)
			})
			.expect_msg(MSG_ID_FIND_EVENT_LOG_GET)
			.reply_with(|req| reply_200_xml(req, xml_of(EVENTS)))
			.expect_msg(MSG_ID_FIND_EVENT_LOG_CLOSE)
			.reply_with(reply_200_empty)
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let devices = [EventLogDevice {
			uid: "9527000HUBCHILD1",
			logic_chn_bitmap: None,
		}];
		let (early, late) = window(2026, 9, 8, 10);
		let rows = cam
			.search_event_log(&event_params(&devices, &early, &late))
			.await
			.expect("ok");
		assert_eq!(rows.len(), 2);
		assert_eq!(rows[0].alarm_type, "people");
		assert_eq!(rows[0].uid.as_deref(), Some("9527000HUBCHILD1"));
		assert_eq!(rows[0].has_rec_file, Some(true));
		assert_eq!(rows[0].encrypted, Some(false));
		assert_eq!(rows[0].start_time.as_ref().unwrap().hour, Some(21));
		assert_eq!(rows[1].has_rec_file, Some(false), "an event without a clip");
		assert_eq!(rows[1].deleted, Some(true));
		assert_eq!(rows[1].end_time, None);
	}

	#[tokio::test]
	async fn event_log_get_pages_with_the_open_handle() {
		// The hub answers pages under a DIFFERENT handle than the search
		// pages with (captured: open 0, page <handle>1</handle>). Pin that
		// we keep paging with the open's handle.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_EVENT_LOG_OPEN)
			.reply_with(|req| {
				reply_200_xml(
					req,
					BcXml {
						find_event_log: Some(Box::new(FindEventLog {
							version: xml_ver(),
							handle: Some(0),
							max_event_count: Some(60),
							..Default::default()
						})),
						..Default::default()
					},
				)
			})
			.expect_msg(MSG_ID_FIND_EVENT_LOG_GET)
			.reply_with_xml(|req, xml| {
				let f = xml
					.find_event_log
					.as_ref()
					.expect("the get carries the envelope");
				assert_eq!(f.handle, Some(0), "pages with the OPEN's handle");
				assert_eq!(f.max_event_count, Some(60), "and the open's page size");
				reply_200_xml(req, xml_of(EVENTS))
			})
			.expect_msg(MSG_ID_FIND_EVENT_LOG_CLOSE)
			.reply_with_xml(|req, xml| {
				let f = xml
					.find_event_log
					.as_ref()
					.expect("the close carries the envelope");
				assert_eq!(f.handle, Some(0), "closes the OPEN's handle");
				assert_eq!(
					f.max_event_count, None,
					"the captured close carries only the handle"
				);
				reply_200_xml(req, BcXml::default())
			})
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let devices = [EventLogDevice {
			uid: "x",
			logic_chn_bitmap: None,
		}];
		let (early, late) = window(2026, 9, 8, 10);
		cam.search_event_log(&event_params(&devices, &early, &late))
			.await
			.expect("ok");
	}

	#[tokio::test]
	async fn event_log_search_requires_devices() {
		let mock = MockConnection::new().build().await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (early, late) = window(2026, 9, 8, 10);
		let err = cam
			.search_event_log(&event_params(&[], &early, &late))
			.await
			.expect_err("a search naming no device answers nothing useful");
		assert!(matches!(err, Error::Usage(_)), "got {err:?}");
	}

	#[tokio::test]
	async fn alarm_search_reports_a_refused_open_and_pages_nothing() {
		// The open refuses: no handle, so no paging and no close to leak.
		// The script holds only the open; any follow-up would trip the
		// mock's msg_id assertion or its end-of-script break.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_OPEN)
			.reply_with(|req| reply_err_code(req, 400))
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (start, end) = day(2026, 9, 20);
		let err = cam
			.search_alarm_videos(&params("x", &start, &end))
			.await
			.expect_err("400");
		assert!(
			matches!(err, Error::CameraServiceUnavailable { code: 400, .. }),
			"got {err:?}"
		);
	}

	#[tokio::test]
	async fn event_log_search_reports_a_standalone_as_other() {
		// Measured: a standalone answers the 516 open with 200 and an empty
		// body. That must not read as "no events".
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_EVENT_LOG_OPEN)
			.reply_with(|req| reply_200_xml(req, BcXml::default()))
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let devices = [EventLogDevice {
			uid: "x",
			logic_chn_bitmap: None,
		}];
		let (early, late) = window(2026, 9, 8, 10);
		let err = cam
			.search_event_log(&event_params(&devices, &early, &late))
			.await
			.expect_err("standalone cameras have no hub event log");
		assert!(matches!(err, Error::Other(_)), "got {err:?}");
	}

	#[tokio::test]
	async fn alarm_search_open_request_carries_the_channel_extension() {
		// The captures' Extension-vs-header split: the Extension names the
		// target channel, the header stays this session's counter.
		let mock = MockConnection::new()
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_OPEN)
			.reply_with_xml(|req, xml| {
				let ext = match &req.body {
					BcBody::ModernMsg(ModernMsg { extension, .. }) => {
						extension.as_ref().expect("the 272 carries an Extension")
					}
					_ => panic!("modern msg expected"),
				};
				assert_eq!(ext.channel_id, Some(3));
				assert_eq!(ext.chn_type, None, "the 272 Extension is channelId-only");
				assert_eq!(req.meta.channel_id, 0, "header is the session channel");
				let f = xml
					.find_alarm_video
					.as_ref()
					.expect("body carries the search");
				assert_eq!(f.channel_id, Some(3), "the body repeats the channel");
				assert_eq!(f.uid.as_deref(), Some("9527000HUBCHILD0"));
				reply_200_xml(
					req,
					BcXml {
						find_alarm_video: Some(Box::new(FindAlarmVideo {
							version: xml_ver(),
							file_handle: Some(7),
							..Default::default()
						})),
						..Default::default()
					},
				)
			})
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_GET)
			.reply_with(|req| reply_200_xml(req, xml_of(FINISHED_EMPTY)))
			.expect_msg(MSG_ID_FIND_ALARM_VIDEO_CLOSE)
			.reply_with(reply_200_empty)
			.build()
			.await;
		let cam = BcCamera::from_mock_connection(mock).await;
		let (start, end) = day(2026, 9, 16);
		let mut p = params("9527000HUBCHILD0", &start, &end);
		p.channel = 3;
		let rows = cam.search_alarm_videos(&p).await.expect("ok");
		assert!(rows.is_empty(), "the script answers one finished page");
	}
}
