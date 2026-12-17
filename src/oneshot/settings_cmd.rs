//! `bairelay settings` — the settings engine on the command line.
//!
//! # Why this command exists instead of one flag per setting
//!
//! The bridge already knows how to read every settings family the Baichuan
//! protocol prints, and it knows how to do it *correctly*: read the block, patch
//! one tag, send the **whole** block back, re-read it, and report what the camera
//! kept. That law lives in [`crate::settings`] and is the reason a value published
//! to Home Assistant can be trusted. Writing a second, flatter copy of it for the
//! CLI — a `--bright 130` that rebuilt `<VideoInput>` from scratch — would put a
//! path next to the careful one that amputates blocks and lies about success. So
//! this command does not implement any protocol logic: it drives the same engine,
//! with a `crate::settings::Sink` that buffers instead of publishing.
//!
//! The consequence is worth stating plainly: **a leaf printed here is the leaf the
//! bridge would have retained**, because the code that produced it is the same.
//! That makes the command useful as a field diagnostic in its own right — it is
//! how you check what `status/<family>/…` is about to say, or what it should have
//! said, without standing up a broker.
//!
//! # The battery is why the argument checks come first
//!
//! Every family is a radio command, and on a battery doorbell a command is a
//! wake-up the camera may refuse. So `--set osd.nosuchleaf=1` — a typo about the
//! operator's own command line — is refused by [`Request::check`] in
//! microseconds, having never connected. The validation used is
//! [`bairelay_mqtt::settings::SettingCommand::parse`], the one the MQTT control
//! topic uses: the CLI and Home Assistant cannot therefore disagree about whether
//! a sensitivity of 60 is legal.
//!
//! # Writes report the re-read, never the request
//!
//! [`Outcome::Settings::writes`] carries what was asked for and what the camera
//! holds afterwards; [`Outcome::Settings::families`] carries only the camera's own
//! text. A write the firmware acked with 200 and then ignored is visible here as
//! `requested != kept` — the failure a cached "OK" used to hide.

use std::time::Duration;

use anyhow::{Context, Result};
use bairelay_mqtt::settings::{has_writer, no_writer_reason, Family, SettingCommand};
use bairelay_neolink_core::bc_protocol::BcCamera;

use crate::settings::{self, Sink, Verdict};

use super::errors::UsageError;
use super::output::{Outcome, SettingsFamily, SettingsLeaf, SettingsWrite};

/// One family the operator asked to see or to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
	pub family: Family,
}

/// One `--set famille.feuille=valeur`, kept as the three parts so the error
/// messages can name the exact piece that was wrong.
#[derive(Debug, Clone, PartialEq)]
pub struct Write {
	pub family_slug: String,
	pub leaf: String,
	pub value: String,
	/// Filled by [`Request::check`]: the validated command, ready for the engine.
	pub command: Option<SettingCommand>,
}

impl Write {
	/// The operator's own text, rebuilt. Error messages quote what was typed —
	/// a message that names the family and leaf but drops the value leaves the
	/// reader guessing which of the three was the problem.
	pub fn spec(&self) -> String {
		format!("{}={}", self.path(), self.value)
	}

	/// `<family>.<leaf>`, the way `--set` spells it and the way the report names
	/// a setting.
	pub fn path(&self) -> String {
		format!("{}.{}", self.family_slug, self.leaf)
	}
}

/// Everything the operator asked for.
#[derive(Debug, Default, Clone)]
pub struct Request {
	pub reads: Vec<Read>,
	pub writes: Vec<Write>,
}

/// The word that means "every family the bridge models".
pub const ALL: &str = "all";

impl Request {
	/// True when neither a read nor a write was asked for.
	pub fn is_empty(&self) -> bool {
		self.reads.is_empty() && self.writes.is_empty()
	}

	/// Reject everything that can be rejected without talking to the camera:
	/// unknown family, unknown leaf, value outside the protocol bounds, and a
	/// family written twice with different values.
	///
	/// The bounds come from [`SettingCommand::parse`], which is the MQTT control
	/// path's own validator — see the module docs for why sharing it matters.
	pub fn check(&mut self) -> Result<()> {
		for write in self.writes.iter_mut() {
			let family = Family::from_slug(&write.family_slug).ok_or_else(|| {
				UsageError::new(format!(
					"--set {}: unknown settings family '{}'. Known families: {}",
					write.value,
					write.family_slug,
					family_list()
				))
			})?;
			let command =
				SettingCommand::parse(family, &write.leaf, &write.value).ok_or_else(|| {
					// Two refusals wear this one face and send the operator two
					// different places. A leaf that would take some other value
					// means the value is the typo: go and read the bounds. A
					// family with no writer at all means no value is ever going
					// to work, and pointing at "the accepted leaves" would send
					// them hunting for a leaf that does not exist — on a camera
					// they just paid a wake-up to look at.
					if has_writer(family) {
						UsageError::new(format!(
							"--set {spec} is not a value this bridge will send to {}.{}\n\
							 Check the accepted leaves and ranges with \
							 `bairelay settings <camera> {slug}` (read-only), or on the \
							 `status/{slug}/json` topic.",
							write.family_slug,
							write.leaf,
							spec = write.spec(),
							slug = family.slug()
						))
					} else {
						UsageError::new(format!(
							"{slug} is read-only: this bridge has no command for it, \
							 so --set {leaf} cannot be sent whatever its value.\n\
							 `bairelay settings <camera> {slug}` shows what the camera \
							 reported; the value is changed on the camera itself \
							 (its own app), not here.",
							slug = family.slug(),
							leaf = write.leaf,
						))
					}
				})?;
			write.command = Some(command);
		}
		// Two writes to one leaf would silently make the outcome depend on
		// argument order. Refusing is cheaper than explaining it.
		for (i, a) in self.writes.iter().enumerate() {
			for b in &self.writes[i + 1..] {
				if a.family_slug == b.family_slug && a.leaf == b.leaf {
					return Err(UsageError::new(format!(
						"{} is written twice ({} then {}): pass one value per setting",
						a.path(),
						a.value,
						b.value
					))
					.into());
				}
			}
		}
		Ok(())
	}

	/// The nominal radio cost of this pass, the same accounting the wake burst
	/// uses (`crate::burst::cost`) plus two commands per write (the SET and the
	/// re-read that follows it). `Ai` costs nothing: it is a verdict, not a read.
	///
	/// "Nominal" is doing real work here: a family the camera refuses once is
	/// retried, and a retry is one command more that cannot be predicted.
	pub fn radio_cost(&self) -> usize {
		let mut families: Vec<Family> = self.reads.iter().map(|r| r.family).collect();
		let mut cost = 0usize;
		for family in &families {
			cost += crate::burst::cost(*family);
		}
		for write in &self.writes {
			let Some(command) = write.command.as_ref() else {
				continue;
			};
			let family = command.family();
			// A family both read and written is read by the write itself, so the
			// read is not paid twice.
			if !families.contains(&family) {
				cost += crate::burst::cost(family);
				families.push(family);
			}
			cost += 2;
		}
		cost
	}

	/// The op deadline for this pass. `runner::run`'s 30 s default is sized for a
	/// single request/response; a full re-read is a tour of some fifteen blocks,
	/// and on a sleeping camera each one waits for the radio to wake. Cutting that
	/// tour off at 30 s would report "timeout" for families the camera had already
	/// answered — the same false negative the bridge took care to avoid.
	pub fn op_timeout(&self) -> Duration {
		// 30 s of grace for connect + login + the first blocks, then 4 s per
		// radio command, capped: a pass that would need ten minutes is a
		// mistaken `all` on a camera that is not going to answer, and there the
		// operator wants the report, not an open session.
		let commands = self.radio_cost();
		let needed = 30 + 4 * commands.min(40);
		Duration::from_secs(needed.min(300) as u64)
	}
}

/// Every family slug, for the error messages — also what `run_support` prints
/// when the operator named no family at all.
pub(crate) fn family_list() -> String {
	Family::ALL
		.iter()
		.map(|f| f.slug())
		.chain(std::iter::once(ALL))
		.collect::<Vec<_>>()
		.join(", ")
}

/// Read the listed families, apply the listed writes, and report the blocks as
/// the camera holds them now.
///
/// Reads go first: the write path needs to know what the camera printed anyway
/// (it is a read-modify-write), and seeing the starting values in the same report
/// is what makes a `requested != kept` legible.
pub async fn run(cam: &BcCamera, request: Request) -> Result<Outcome> {
	// Nothing here should cost a wake-up: an unknown family is a typo.
	let mut request = request;
	request.check()?;

	// One sink for the whole pass: the engine's leaves accumulate family by
	// family, and the last word on a leaf wins — exactly as the last retained
	// publish is the one Home Assistant keeps.
	let mut out = Sink::recording();
	let mut verdicts: Vec<(Family, Verdict)> = Vec::new();
	let mut writes: Vec<SettingsWrite> = Vec::new();
	let commands = request.radio_cost();

	for read in &request.reads {
		let (family, verdict) = settings::read_family(cam, &mut out, read.family).await;
		verdicts.push((family, verdict));
	}

	for write in &request.writes {
		let command = write
			.command
			.as_ref()
			.expect("Request::check fills every write before run");
		let family = command.family();
		apply(cam, &mut out, command, &mut writes, &mut verdicts)
			.await
			.with_context(|| {
				format!(
					"writing {} ({}): the camera refused or never answered",
					family.slug(),
					command.leaf()
				)
			})?;
	}

	let families = collect(&out, &verdicts);
	Ok(Outcome::Settings {
		changed: !writes.is_empty(),
		commands,
		families,
		writes,
	})
}

/// One `--set`: the engine's own read-modify-write, then a record of what the
/// camera kept against what was asked.
///
/// A successful write is the **strongest** verdict a family can get — a block
/// that came back and was stored proves writability better than a read did — so
/// it overwrites an earlier `NotWritable` from the read pass. It never invents
/// one: if the write is refused, whatever the read said stands.
async fn apply(
	cam: &BcCamera,
	out: &mut Sink<'_>,
	command: &SettingCommand,
	writes: &mut Vec<SettingsWrite>,
	verdicts: &mut Vec<(Family, Verdict)>,
) -> Result<()> {
	let family = command.family();
	let requested = setting_value(command);
	settings::apply_setting(cam, out, command).await?;

	// What the engine just recorded for this family is the re-read: that is the
	// only answer that counts.
	let kept = out
		.reports()
		.iter()
		.find(|r| r.family == family.slug())
		.and_then(|r| {
			r.leaves
				.iter()
				.find(|l| l.leaf == command.leaf())
				.and_then(|l| l.value.clone())
		});
	if kept.as_deref() != Some(requested.as_str()) {
		tracing::warn!(
			family = family.slug(),
			leaf = command.leaf(),
			requested,
			kept = kept.as_deref().unwrap_or("<absent>"),
			"the camera accepted the write then kept another value: the re-read is what is reported"
		);
	}
	writes.push(SettingsWrite {
		family: family.slug().to_string(),
		leaf: command.leaf().to_string(),
		requested,
		kept,
	});
	set_verdict(verdicts, family, Verdict::Writable);
	Ok(())
}

/// The value a validated command carries, as it went into the block.
fn setting_value(command: &SettingCommand) -> String {
	use SettingCommand::*;
	match command {
		AudioGeneralVolume(v)
		| AudioVolume(v)
		| AudioVisitorVolume(v)
		| DenoiseLevel(v)
		| ImageBright(v)
		| ImageContrast(v)
		| ImageSaturation(v)
		| ImageHue(v)
		| ImageSharpen(v)
		| MotionSensitivity(v)
		| PirSensitivity(v)
		| PirInterval(v)
		| NtpServer(v)
		| NtpInterval(v)
		| DstOffset(v)
		| AutoRebootHour(v)
		| AutoRebootMinute(v)
		| GeneralTimeFormat(v)
		| GeneralLanguage(v)
		| GeneralDeviceName(v)
		| OsdName(v)
		| ChimeVolume(v) => v.clone(),
		AudioVisitorLoudspeaker(on)
		| DenoiseEnable(on)
		| OsdDatetimeEnable(on)
		| OsdNameEnable(on)
		| OsdWatermark(on)
		| MotionEnable(on)
		| NtpEnable(on)
		| DstEnable(on)
		| AutoRebootEnable(on) => (if *on { "on" } else { "off" }).to_string(),
		ImageDayNight(mode) => mode.as_text().to_string(),
		AutoRebootWeekday(day) => day.as_text().to_string(),
		GeneralOsdFormat(fmt) => fmt.as_text().to_string(),
		ChimeRing { chime_id, music_id } => match chime_id {
			Some(id) => format!("{id} {music_id}"),
			None => music_id.clone(),
		},
	}
}

/// Records a verdict for `family`, keeping the strongest one the pass produced.
fn set_verdict(verdicts: &mut Vec<(Family, Verdict)>, family: Family, verdict: Verdict) {
	match verdicts.iter_mut().find(|(f, _)| *f == family) {
		Some((_, seen)) => {
			// A stored block outranks every other evidence; a read that came back
			// outranks "never attempted". Anything else leaves the earlier verdict
			// alone: a transient miss does not unlock a family, and a read-only
			// structural verdict is not undone by a failed write.
			if matches!(verdict, Verdict::Writable) || matches!(seen, Verdict::Unknown) {
				*seen = verdict;
			}
		}
		None => verdicts.push((family, verdict)),
	}
}

/// Merge what the engine recorded with the verdicts the pass reached, one entry
/// per family, in the order the operator named them.
fn collect(out: &Sink<'_>, verdicts: &[(Family, Verdict)]) -> Vec<SettingsFamily> {
	out.reports()
		.iter()
		.map(|report| {
			let verdict = Family::from_slug(&report.family).and_then(|family| {
				// A family with no SET path can never be written, whatever the
				// engine's carrier probe said, and printing `writable` here would
				// promise a `--set` this same command refuses one line later. The
				// downgrade goes one way only: a family that does have a writer
				// keeps its engine verdict, because that is where a real camera
				// refusal (`<MdAlarm>` in place of `<MD>`) shows up.
				if !has_writer(family) {
					return Some(verdict_slug(Verdict::NotWritable).to_string());
				}
				verdicts
					.iter()
					.find(|(f, _)| *f == family)
					.map(|(_, v)| verdict_slug(*v).to_string())
			});
			SettingsFamily {
				family: report.family.clone(),
				verdict,
				reason: report.reason.clone(),
				// A separate field rather than a merge into `reason`: that one is
				// the camera refusing *this* camera's block, and printing it for a
				// healthy battery would report a refusal that never happened. This
				// one is the bridge saying what it cannot do here, on every camera.
				not_writable: Family::from_slug(&report.family)
					.and_then(no_writer_reason)
					.map(str::to_string),
				leaves: report
					.leaves
					.iter()
					.map(|leaf| SettingsLeaf {
						name: leaf.leaf.to_string(),
						value: leaf.value.clone(),
					})
					.collect(),
				json: report.json.clone(),
			}
		})
		.collect()
}

/// A verdict in the words the operator reads. The four are kept distinct because
/// they carry four different obligations: `read-only` means do not retry,
/// `transient` means retry, `unknown` means nothing was proved.
pub(crate) fn verdict_slug(verdict: Verdict) -> &'static str {
	match verdict {
		Verdict::Writable => "writable",
		Verdict::NotWritable => "read-only",
		Verdict::Transient => "transient",
		Verdict::Unknown => "unknown",
	}
}

/// Expand the family words the operator typed into families, refusing an unknown
/// word **before** the camera is woken. `all` is the whole catalogue, in the
/// order a `query/settings` re-read uses.
pub fn parse_families(words: &[String]) -> Result<Vec<Read>> {
	let mut out: Vec<Read> = Vec::new();
	for word in words {
		if word == ALL {
			out.extend(Family::ALL.iter().map(|f| Read { family: *f }));
			continue;
		}
		let family = Family::from_slug(word).ok_or_else(|| {
			UsageError::new(format!(
				"unknown settings family '{word}'. Known families: {}",
				family_list()
			))
		})?;
		if !out.iter().any(|r| r.family == family) {
			out.push(Read { family });
		}
	}
	Ok(out)
}

/// Split one `--set famille.feuille=valeur` into its three parts, blaming the
/// piece that is missing rather than the whole string.
pub fn parse_set(spec: &str) -> Result<Write> {
	let (path, value) = spec.split_once('=').ok_or_else(|| {
		UsageError::new(format!(
			"--set {spec} has no '=': the form is --set <family>.<leaf>=<value>, \
			 for example --set image.bright=130"
		))
	})?;
	let (family_slug, leaf) = path.split_once('.').ok_or_else(|| {
		UsageError::new(format!(
			"--set {path} names no leaf: write <family>.<leaf>={value}, \
			 for example image.bright={value}"
		))
	})?;
	if family_slug.is_empty() || leaf.is_empty() {
		return Err(UsageError::new(format!(
			"--set {spec} is missing a family or a leaf around the '.'"
		))
		.into());
	}
	Ok(Write {
		family_slug: family_slug.to_string(),
		leaf: leaf.to_string(),
		value: value.to_string(),
		command: None,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn write(spec: &str) -> Write {
		parse_set(spec).unwrap()
	}

	fn request_of(words: &[&str]) -> Request {
		Request {
			reads: parse_families(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
				.unwrap(),
			writes: Vec::new(),
		}
	}

	// ── What the operator typed ──────────────────────────────────────────

	#[test]
	fn a_known_family_is_accepted() {
		let reads = parse_families(&["image".to_string()]).unwrap();
		assert_eq!(
			reads,
			vec![Read {
				family: Family::Image
			}]
		);
	}

	/// `all` is the burst's own order, so the report reads the way a
	/// `query/settings` re-read does.
	#[test]
	fn all_is_the_whole_catalogue_in_burst_order() {
		let reads = parse_families(&[ALL.to_string()]).unwrap();
		assert_eq!(reads.len(), Family::ALL.len());
		assert_eq!(reads.first().unwrap().family, Family::Battery);
		// `ai` last, and it costs no radio command: it is a verdict, not a read.
		assert_eq!(reads.last().unwrap().family, Family::Ai);
	}

	/// Naming a family twice must not pay for it twice.
	#[test]
	fn a_repeated_family_is_read_once() {
		let reads = parse_families(&["osd".to_string(), "osd".to_string()]).unwrap();
		assert_eq!(reads.len(), 1);
	}

	#[test]
	fn an_unknown_family_is_refused_and_lists_the_known_ones() {
		let err = parse_families(&["brightness".to_string()])
			.unwrap_err()
			.to_string();
		assert!(err.contains("brightness"), "{err}");
		assert!(err.contains("image"), "{err}");
		assert!(err.contains(ALL), "{err}");
	}

	#[test]
	fn the_three_shapes_of_a_bad_set_are_named_separately() {
		// No '=' at all.
		let err = parse_set("image.bright").unwrap_err().to_string();
		assert!(err.contains("no '='"), "{err}");
		// No leaf.
		let err = parse_set("image=130").unwrap_err().to_string();
		assert!(err.contains("names no leaf"), "{err}");
		// Empty around the dot.
		let err = parse_set(".bright=130").unwrap_err().to_string();
		assert!(err.contains("missing a family or a leaf"), "{err}");
	}

	/// A value containing '=' is still one value: an NTP host or a device name
	/// is free text, and splitting on the *first* '=' is what keeps it whole.
	#[test]
	fn a_value_may_contain_an_equals_sign() {
		let w = parse_set("general.device_name=a=cam").unwrap();
		assert_eq!(w.value, "a=cam");
	}

	// ── Refused without waking the camera ────────────────────────────────

	/// The bounds come from the MQTT control path's own validator, so a value
	/// Home Assistant would refuse is refused here too — and refused before any
	/// connection exists. `image.bright` is 0-255 by protocol.
	#[test]
	fn a_value_outside_the_protocol_bounds_is_refused() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("image.bright=999")],
		};
		let err = request.check().unwrap_err().to_string();
		assert!(err.contains("image.bright"), "{err}");
		assert!(err.contains("999"), "{err}");
	}

	#[test]
	fn a_leaf_the_family_does_not_have_is_refused() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("osd.nosuchleaf=1")],
		};
		let err = request.check().unwrap_err().to_string();
		assert!(err.contains("osd.nosuchleaf"), "{err}");
	}

	/// A family this bridge cannot write at all must say **that**. Pointing at
	/// "the accepted leaves and ranges" would send the operator hunting for a
	/// leaf that does not exist, and they would blame their own typing.
	#[test]
	fn a_family_with_no_writer_says_so_rather_than_blaming_the_value() {
		for slug in ["mask", "sleep", "wifi", "battery", "ai"] {
			let mut request = Request {
				reads: Vec::new(),
				writes: vec![write(&format!("{slug}.enable=on"))],
			};
			let err = request.check().unwrap_err().to_string();
			assert!(
				err.contains(&format!("{slug} is read-only")) && err.contains("whatever its value"),
				"{slug}: {err}"
			);
			assert!(
				!err.contains("accepted leaves"),
				"{slug}: blamed the value for a missing command: {err}"
			);
			// And it says where the value is actually changed, because the
			// operator still wants the mask on by the end of the evening.
			assert!(err.contains("the camera itself"), "{slug}: {err}");
		}
	}

	/// The other half: a family that **does** have a writer keeps the old advice.
	/// Folding both refusals into one sentence would cost the operator the only
	/// actionable part of the message — the bounds are theirs to fix.
	#[test]
	fn a_writable_family_with_an_out_of_range_value_is_still_blamed_on_the_value() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("motion.sensitivity=999")],
		};
		let err = request.check().unwrap_err().to_string();
		assert!(
			err.contains("is not a value this bridge will send"),
			"{err}"
		);
		assert!(err.contains("accepted leaves and ranges"), "{err}");
		assert!(!err.contains("is read-only"), "{err}");
	}

	#[test]
	fn an_unknown_family_in_a_set_is_refused_by_name() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("brightness.bright=1")],
		};
		let err = request.check().unwrap_err().to_string();
		assert!(
			err.contains("unknown settings family 'brightness'"),
			"{err}"
		);
	}

	/// Two values for one leaf would make the outcome depend on argument order.
	#[test]
	fn writing_one_leaf_twice_is_refused() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("image.bright=100"), write("image.bright=120")],
		};
		let err = request.check().unwrap_err().to_string();
		assert!(err.contains("written twice"), "{err}");
	}

	#[test]
	fn a_legal_write_is_validated_into_a_command() {
		let mut request = Request {
			reads: Vec::new(),
			writes: vec![write("image.bright=130")],
		};
		request.check().unwrap();
		let command = request.writes[0].command.as_ref().unwrap();
		assert_eq!(command.family(), Family::Image);
		assert_eq!(command.leaf(), "bright");
		assert_eq!(setting_value(command), "130");
	}

	// ── What the pass costs ──────────────────────────────────────────────

	#[test]
	fn reading_one_family_costs_what_the_burst_says_it_costs() {
		let request = request_of(&["image"]);
		assert_eq!(request.radio_cost(), crate::burst::cost(Family::Image));
	}

	/// The chime family is five commands on its own — the reason `all` is worth
	/// reporting a cost for at all.
	#[test]
	fn the_chime_family_is_five_commands() {
		assert_eq!(request_of(&["chime"]).radio_cost(), 5);
	}

	/// A write reads its own block (it is read-modify-write), so a family both
	/// read and written is not paid for twice — but the SET and the confirming
	/// re-read are two more commands.
	#[test]
	fn a_family_read_and_written_is_not_read_twice() {
		let read_only = request_of(&["image"]).radio_cost();
		let read_and_write = Request {
			reads: parse_families(&["image".to_string()]).unwrap(),
			writes: vec![{
				let mut w = write("image.bright=130");
				w.command = Some(SettingCommand::parse(Family::Image, "bright", "130").unwrap());
				w
			}],
		}
		.radio_cost();
		assert_eq!(read_and_write, read_only + 2);
	}

	/// Writing a family nobody asked to read still costs its carrier read.
	#[test]
	fn a_write_alone_pays_for_its_carrier_read() {
		let write_only = Request {
			reads: Vec::new(),
			writes: vec![{
				let mut w = write("image.bright=130");
				w.command = Some(SettingCommand::parse(Family::Image, "bright", "130").unwrap());
				w
			}],
		}
		.radio_cost();
		assert_eq!(write_only, crate::burst::cost(Family::Image) + 2);
	}

	/// The 30 s default would cut a full re-read off mid-tour and report
	/// "timeout" for blocks the camera had already answered.
	#[test]
	fn the_deadline_grows_with_the_pass_and_is_capped() {
		assert!(request_of(&["battery"]).op_timeout() > Duration::from_secs(30));
		let all = request_of(&[ALL]).op_timeout();
		assert!(all > request_of(&["image"]).op_timeout());
		assert!(all <= Duration::from_secs(300));
	}

	// ── What gets reported ───────────────────────────────────────────────

	/// A value published by the engine reaches the report with its verdict.
	#[tokio::test]
	async fn a_published_leaf_reaches_the_report_with_its_verdict() {
		let mut out = Sink::recording();
		out.publish_setting(Family::Image, "bright", "130")
			.await
			.unwrap();

		let families = collect(&out, &[(Family::Image, Verdict::Writable)]);
		assert_eq!(families.len(), 1);
		assert_eq!(families[0].verdict.as_deref(), Some("writable"));
		assert_eq!(families[0].leaves[0].value.as_deref(), Some("130"));
	}

	/// A cleared leaf is reported as `None`, not dropped: "the camera did not
	/// answer for this tag" and "nothing changed" are different findings, and a
	/// report that omitted the key would make them read the same.
	#[tokio::test]
	async fn a_cleared_leaf_is_reported_as_absent_not_dropped() {
		let mut out = Sink::recording();
		out.clear_setting(Family::Image, "bright").await.unwrap();

		let families = collect(&out, &[(Family::Image, Verdict::Transient)]);
		assert_eq!(families[0].leaves.len(), 1);
		assert_eq!(families[0].leaves[0].name, "bright");
		assert_eq!(families[0].leaves[0].value, None);
		assert_eq!(families[0].verdict.as_deref(), Some("transient"));
	}

	/// Within one pass the engine may clear a leaf and then publish it; the last
	/// word wins, exactly as the last retained publish is what Home Assistant
	/// keeps.
	#[tokio::test]
	async fn the_last_word_on_a_leaf_wins() {
		let mut out = Sink::recording();
		out.publish_setting(Family::Ntp, "server", "old.example")
			.await
			.unwrap();
		out.publish_setting(Family::Ntp, "server", "ntp.pool")
			.await
			.unwrap();
		let families = collect(&out, &[]);
		assert_eq!(families[0].leaves.len(), 1);
		assert_eq!(families[0].leaves[0].value.as_deref(), Some("ntp.pool"));
	}

	/// A refusal has to be legible as a refusal: the reason is the only thing
	/// that says why a family came back with nothing.
	#[tokio::test]
	async fn a_refusal_is_reported_with_its_reason() {
		let mut out = Sink::recording();
		out.publish_family_reason(Family::Motion, "the camera refused the command (code 400)")
			.await
			.unwrap();
		let families = collect(&out, &[(Family::Motion, Verdict::NotWritable)]);
		assert_eq!(families[0].verdict.as_deref(), Some("read-only"));
		assert_eq!(
			families[0].reason.as_deref(),
			Some("the camera refused the command (code 400)")
		);
		assert!(families[0].leaves.is_empty());
	}

	/// A family the pass only wrote, never read on its own, has no verdict of its
	/// own to report — printed as "not probed" rather than a guess.
	#[tokio::test]
	async fn a_family_without_a_verdict_reports_no_verdict() {
		let mut out = Sink::recording();
		// A clear (`None`) rather than a value: the camera did not answer for it.
		out.clear_setting(Family::Osd, "name").await.unwrap();
		let families = collect(&out, &[]);
		assert_eq!(families[0].verdict, None);
	}

	/// The engine's verdict is about the **carrier** it read back; it has nothing
	/// to say about a family it has no SET command for, and it defaults to
	/// writable. Printing that default would promise a `--set` this same command
	/// refuses — so the read-only families are downgraded here, whatever the
	/// engine passed in.
	#[tokio::test]
	async fn a_family_with_no_writer_is_reported_read_only_even_against_the_engine() {
		let mut out = Sink::recording();
		out.publish_setting(Family::Battery, "voltage", "3.7")
			.await
			.unwrap();
		let familles = collect(&out, &[(Family::Battery, Verdict::Writable)]);
		assert_eq!(familles[0].verdict.as_deref(), Some("read-only"));
		// And it says why: `read-only` beside a perfectly healthy battery is
		// otherwise ambiguous between this camera and this bridge.
		let raison = familles[0]
			.not_writable
			.clone()
			.expect("a read-only family owes a reason");
		assert!(raison.contains("<BatteryInfo>"), "{raison}");
		assert!(
			familles[0].reason.is_none(),
			"the camera refused nothing; `reason` must stay absent: {:?}",
			familles[0].reason
		);
	}

	/// The downgrade is one-way. A family that does have a writer keeps the
	/// engine's answer, because that is where a real camera refusal — the
	/// `<MdAlarm>` carrier standing in for `<MD>` — is visible, and overwriting
	/// it with a blanket verdict would hide the finding.
	#[tokio::test]
	async fn a_family_with_a_writer_keeps_the_engines_verdict() {
		let mut out = Sink::recording();
		out.publish_setting(Family::Image, "bright", "130")
			.await
			.unwrap();
		let familles = collect(&out, &[(Family::Image, Verdict::Writable)]);
		assert_eq!(familles[0].verdict.as_deref(), Some("writable"));
		assert!(
			familles[0].reason.is_none(),
			"a healthy writable family has no reason"
		);

		let mut out = Sink::recording();
		out.publish_setting(Family::Motion, "enable", "1")
			.await
			.unwrap();
		let familles = collect(&out, &[(Family::Motion, Verdict::NotWritable)]);
		assert_eq!(familles[0].verdict.as_deref(), Some("read-only"));
		assert!(
			familles[0].reason.is_none(),
			"the engine recorded no text here"
		);
	}

	/// The two explanations are independent, so both survive: the camera refused
	/// this block, *and* the bridge has no command for the family. Dropping
	/// either would send the operator home with half the diagnosis.
	#[tokio::test]
	async fn a_camera_refusal_and_the_bridges_own_are_kept_apart() {
		let mut out = Sink::recording();
		out.publish_setting(Family::Mask, "enable", "1")
			.await
			.unwrap();
		crate::settings::publish_reason(&mut out, Family::Mask, "the camera answered 500").await;
		let familles = collect(&out, &[]);
		assert_eq!(familles[0].verdict.as_deref(), Some("read-only"));
		assert_eq!(
			familles[0].reason.as_deref(),
			Some("the camera answered 500")
		);
		assert!(
			familles[0].not_writable.is_some(),
			"the bridge's own limit is still true here"
		);
	}

	/// A stored block outranks every other evidence; a transient miss must not
	/// undo a proven writability, and a failed write must not undo a structural
	/// read-only verdict. This is the field regression the four verdicts exist
	/// for.
	#[test]
	fn the_strongest_verdict_of_the_pass_wins() {
		let mut verdicts = Vec::new();
		set_verdict(&mut verdicts, Family::Image, Verdict::Writable);
		set_verdict(&mut verdicts, Family::Image, Verdict::Transient);
		assert_eq!(
			verdicts[0].1,
			Verdict::Writable,
			"a transient miss does not unlock"
		);

		let mut verdicts = Vec::new();
		set_verdict(&mut verdicts, Family::Osd, Verdict::NotWritable);
		set_verdict(&mut verdicts, Family::Osd, Verdict::Writable);
		assert_eq!(
			verdicts[0].1,
			Verdict::Writable,
			"a stored write does outrank"
		);

		let mut verdicts = Vec::new();
		set_verdict(&mut verdicts, Family::Motion, Verdict::NotWritable);
		set_verdict(&mut verdicts, Family::Motion, Verdict::Unknown);
		assert_eq!(
			verdicts[0].1,
			Verdict::NotWritable,
			"nothing proved changes nothing"
		);
	}

	#[test]
	fn the_four_verdicts_are_named_as_the_bridge_names_them() {
		assert_eq!(verdict_slug(Verdict::Writable), "writable");
		assert_eq!(verdict_slug(Verdict::NotWritable), "read-only");
		assert_eq!(verdict_slug(Verdict::Transient), "transient");
		assert_eq!(verdict_slug(Verdict::Unknown), "unknown");
	}

	/// Every command shape has to render, or a successful write would be reported
	/// with an empty "asked" value.
	#[test]
	fn every_command_shape_has_a_readable_value() {
		let cases = [
			(Family::Audio, "general_volume", "50"),
			(Family::Audio, "visitor_loudspeaker", "on"),
			(Family::Image, "day_night", "blackAndWhite"),
			(Family::AutoReboot, "weekday", "Tuesday"),
			(Family::General, "osd_format", "YMD"),
			(Family::Dst, "offset", "1"),
			(Family::Ntp, "server", "ntp.example.org"),
		];
		for (family, leaf, payload) in cases {
			let command = SettingCommand::parse(family, leaf, payload)
				.unwrap_or_else(|| panic!("{family:?}.{leaf}={payload} should parse"));
			let shown = setting_value(&command);
			assert!(!shown.is_empty(), "{family:?}.{leaf} renders empty");
		}
	}

	#[test]
	fn an_empty_request_is_empty_and_a_read_is_not() {
		assert!(Request::default().is_empty());
		assert!(!request_of(&["image"]).is_empty());
	}
}
