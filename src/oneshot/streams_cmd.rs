//! `streams` — the encode tables (`<StreamInfoList>`).
//!
//! The camera answers with one table per stream (`mainStream`, `subStream`, …):
//! the resolution it is configured for, the framerate and bitrate it uses, and the
//! **tables of values it will accept**. The last two are why this command is worth
//! a radio command: a request for a resolution or a bitrate the model does not
//! offer is refused with a bare code, and the tables are the only local way to see
//! what the firmware would have taken. The tables are kept as the camera printed
//! them — comma-separated numbers — rather than parsed into a list, because the
//! order and separators are not documented consistently across firmwares and a
//! mis-parsed table is worse than an unparsed one.
//!
//! Read-only, like the reference client's `encode get`: writing an encode table is
//! not implemented in the core, and offering a `--set` here would promise a write
//! path that does not exist.

use anyhow::{Context, Result};
use bairelay_neolink_core::bc::xml::{EncodeTable, StreamInfoList};
use bairelay_neolink_core::bc_protocol::BcCamera;

use super::output::{Outcome, StreamEntry};

/// Reads every encode table the camera prints.
pub async fn run(cam: &BcCamera) -> Result<Outcome> {
	let info = cam
		.get_stream_info()
		.await
		.context("get_stream_info failed")?;
	Ok(Outcome::Streams {
		streams: tables_of(&info),
	})
}

/// Flatten the reply. A camera may print several `<StreamInfo>` blocks (one per
/// channel group); they are reported one after another rather than merged, since
/// two blocks naming the same stream is information, not something to resolve.
fn tables_of(info: &StreamInfoList) -> Vec<StreamEntry> {
	info.stream_infos
		.iter()
		.flat_map(|block| block.encode_tables.iter().map(entry_of))
		.collect()
}

fn entry_of(table: &EncodeTable) -> StreamEntry {
	StreamEntry {
		name: table.name.clone(),
		width: Some(table.resolution.width),
		height: Some(table.resolution.height),
		framerate: table.default_framerate,
		bitrate: table.default_bitrate,
		framerate_table: non_empty(&table.framerate_table),
		bitrate_table: non_empty(&table.bitrate_table),
	}
}

/// An empty table is a tag the camera printed with nothing in it. Reported as
/// absent rather than `""`: the JSON consumer distinguishes "no table" from
/// "a table holding one empty string", and the two mean different things.
fn non_empty(text: &str) -> Option<String> {
	let trimmed = text.trim();
	(!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Trait-object route: `get_stream_info` lives on the concrete `BcCamera` and
/// pointedly not on `CameraDriver`, so the real body is dispatched from
/// `run_support`. Reaching this arm means that branch was skipped (same
/// convention as `audio_settings::run_via_driver`).
pub async fn run_via_driver(
	_cam: &dyn bairelay_neolink_core::bc_protocol::CameraDriver,
) -> Result<Outcome> {
	anyhow::bail!("streams requires a concrete BcCamera; not supported through CameraDriver")
}

#[cfg(test)]
mod tests {
	use super::*;
	use bairelay_neolink_core::bc::xml::{StreamInfo, StreamResolution};

	fn list(tables: Vec<EncodeTable>) -> StreamInfoList {
		StreamInfoList {
			stream_infos: vec![StreamInfo {
				channel_bits: 1,
				encode_tables: tables,
			}],
		}
	}

	fn table(name: &str) -> EncodeTable {
		EncodeTable {
			name: name.into(),
			resolution: StreamResolution {
				width: 2304,
				height: 1296,
			},
			default_framerate: 15,
			default_bitrate: 3072,
			framerate_table: "15,20,25".into(),
			bitrate_table: "1024,2048,3072".into(),
		}
	}

	#[test]
	fn the_named_values_and_the_tables_come_through() {
		let entries = tables_of(&list(vec![table("mainStream"), table("subStream")]));
		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].name, "mainStream");
		assert_eq!(
			(entries[0].width, entries[0].height),
			(Some(2304), Some(1296))
		);
		assert_eq!((entries[0].framerate, entries[0].bitrate), (15, 3072));
		assert_eq!(entries[0].framerate_table.as_deref(), Some("15,20,25"));
		assert_eq!(entries[1].name, "subStream");
	}

	/// An empty table tag must not appear as `""` — see [`non_empty`].
	#[test]
	fn an_empty_table_is_absent_not_blank() {
		let mut t = table("mainStream");
		t.bitrate_table = "   ".into();
		let entries = tables_of(&list(vec![t]));
		assert_eq!(entries[0].bitrate_table, None);
	}

	#[test]
	fn a_zero_resolution_is_still_reported() {
		let mut t = table("mainStream");
		t.resolution = StreamResolution::default();
		let entries = tables_of(&list(vec![t]));
		// Width and height are plain numbers in the protocol, so a 0 is the
		// camera's answer and not a missing tag: it is kept, not turned into null.
		assert_eq!((entries[0].width, entries[0].height), (Some(0), Some(0)));
	}
}
