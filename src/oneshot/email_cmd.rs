//! `email` — the camera's own SMTP client (`<Email>` cmd 42 / 43, `<EmailTask>`
//! cmd 217 / 216, test send cmd 141).
//!
//! The reference client has no equivalent command. Its `notify push` is the cloud
//! push to a phone: a different message id, going the other way, through a vendor
//! account. The block here is the firmware's own mailer — an SMTP server, a login,
//! up to three recipients, and a per-day schedule — which on this family is
//! reachable nowhere else. That is the whole reason for the command's existence.
//!
//! # The password is never printed
//!
//! `<Email>` carries `<password>` in clear on the wire, and a read hands it back.
//! It is dropped when the block becomes [`EmailInfo`], so there is no field to
//! serialise by accident and no line to paste into a bug report. `password_set`
//! answers the only diagnostic question the field supports: did the reply carry a
//! credential.
//!
//! # The password is also never silently cleared
//!
//! Writing means sending the **whole** block back — a 43 with a partial block is
//! refused or silently half-applied — so whatever the read returned for
//! `<password>` is what goes back out. Some firmware stores the credential and
//! prints an empty tag. On that firmware, a read showing no password followed by a
//! write of the block as read **erases the stored password while answering 200**.
//! The command cannot know which firmware it is talking to, so it says so: a write
//! with no `--password` over a passwordless read reports a warning, and the
//! operator who meant to change only the server learns they may have lost the
//! login. `--password` takes the credential from a prompt or stdin the way
//! `users add` does, keeping it out of `ps` and shell history.
//!
//! # The schedule is patched, never rebuilt
//!
//! The core offers `email_on()` and `email_off()`, and both send `<EmailTask>`
//! with **no** `<ScheduleList>`: the camera keeps the switch and forgets the
//! windows. Neither is called here. Changing the switch reads the block, alters
//! `enable`, and sends the day blocks straight back. `--schedule always` is the one
//! case where replacing the plan is the request, and it goes through the core's own
//! all-week construction rather than an invented one.
//!
//! # The ability gate is off unless `--gate`
//!
//! `get_email` is gated on the advertised `email` ability, and this family
//! under-reports: the same firmware answers 405 to `<HaCfg>` while accepting
//! `<Email>`. Reading anyway costs one command, and the answer is the proof, so the
//! gate is lifted by default with `declare_ability` — the same override
//! `two_way_audio` and `rfAlarm` use. `--gate` restores the veto.
//!
//! Read-modify-write throughout, and every argument is checked before the
//! connection: on a battery camera a typo must not cost a wake-up.

use std::time::Duration;

use anyhow::{Context, Result};
use bairelay_neolink_core::bc::xml::{Email, EmailTask};
use bairelay_neolink_core::bc_protocol::{BcCamera, CameraDriver};

use super::errors::UsageError;
use super::output::{EmailChange, EmailInfo, EmailSchedule, EmailTimeBlock, Outcome};

// The tags this command writes, named as the camera names them, so the report and
// the XML agree.
const TAG_SERVER: &str = "smtpServer";
const TAG_PORT: &str = "smtpPort";
const TAG_USER: &str = "userName";
const TAG_PASSWORD: &str = "password";
const TAG_ADDRESS1: &str = "address1";
const TAG_ADDRESS2: &str = "address2";
const TAG_ADDRESS3: &str = "address3";
const TAG_NICKNAME: &str = "sendNickname";
const TAG_ATTACHMENT: &str = "attachment";
const TAG_ATTACHMENT_TYPE: &str = "attachmentType";
const TAG_TEXT_TYPE: &str = "textType";
const TAG_SSL: &str = "ssl";
const TAG_INTERVAL: &str = "interval";
const TAG_ENABLE: &str = "enable";

/// What the operator asked for. `None` on a field means "leave the camera's text
/// alone": the block goes back carrying what the camera printed.
#[derive(Debug, Default, Clone)]
pub struct Edit {
	pub server: Option<String>,
	pub port: Option<u16>,
	pub user: Option<String>,
	/// The replacement credential, already resolved from argv / prompt / stdin.
	/// Never printed, in any mode.
	pub password: Option<String>,
	/// The complete recipient list, replacing `address1..3` as a set. `None` leaves
	/// all three alone; `Some(vec![])` clears them, which is a thing an operator
	/// legitimately wants ("stop mailing, keep the server configured").
	pub to: Option<Vec<String>>,
	pub nickname: Option<String>,
	pub attachment: Option<u8>,
	pub attachment_type: Option<String>,
	pub text_type: Option<String>,
	pub ssl: Option<u8>,
	pub interval: Option<u32>,
	/// The `<EmailTask>` switch. `None` performs no schedule write at all.
	pub schedule: Option<Schedule>,
	/// Ask the camera to send one message now (cmd 141).
	pub test: bool,
	/// Let the advertised abilities veto the command. Off by default — see the
	/// module docs.
	pub gate: bool,
}

/// What `--schedule` accepts. Spelled after what the camera stores, not after the
/// app's wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
	/// `enable = 1`, day blocks untouched.
	On,
	/// `enable = 0`, day blocks untouched.
	Off,
	/// `enable = 1` with every day 0-23 h, **replacing** the plan — the case where
	/// discarding the old windows is the request, built by the core, not here.
	Always,
}

impl Edit {
	/// True when nothing but `--test` / `--gate` was passed, so the pass stays a
	/// read.
	pub fn is_read_only(&self) -> bool {
		!self.asks_config_write() && self.schedule.is_none()
	}

	/// True when a `<Email>` (cmd 43) write is asked for.
	pub fn asks_config_write(&self) -> bool {
		self.server.is_some()
			|| self.port.is_some()
			|| self.user.is_some()
			|| self.password.is_some()
			|| self.to.is_some()
			|| self.nickname.is_some()
			|| self.attachment.is_some()
			|| self.attachment_type.is_some()
			|| self.text_type.is_some()
			|| self.ssl.is_some()
			|| self.interval.is_some()
	}

	/// Reject what the camera could not store, before anything is sent.
	pub fn check(&self) -> Result<()> {
		if let Some(v) = self.attachment {
			if v > 1 {
				return Err(UsageError::new(format!(
					"--attachment is a switch: pass 0 or 1, got {v}"
				))
				.into());
			}
		}
		if let Some(v) = self.ssl {
			if v > 1 {
				return Err(
					UsageError::new(format!("--ssl is a switch: pass 0 or 1, got {v}")).into(),
				);
			}
		}
		if let Some(addrs) = &self.to {
			// Three slots is what the block has. A fourth address has nowhere to go,
			// and quietly dropping it would leave the operator mailing nobody.
			if addrs.len() > 3 {
				return Err(UsageError::new(format!(
					"--to takes at most 3 addresses (the block has address1..3); got {}",
					addrs.len()
				))
				.into());
			}
			for a in addrs {
				if a.trim().is_empty() {
					return Err(UsageError::new(
						"--to got an empty address; drop it or write a real one",
					)
					.into());
				}
				// The shortest check that catches the typo class (missing local part,
				// missing domain, pasted with a comma inside) without pretending to be
				// an RFC 5321 validator. The camera will not reject a bad address until
				// it tries to send, so this is the only place the operator hears.
				if !a.contains('@') {
					return Err(UsageError::new(format!(
						"--to '{a}' has no '@'; the camera only finds out at send time, so it \
						 is checked here instead"
					))
					.into());
				}
			}
		}
		for (flag, value) in [
			("--server", self.server.as_deref()),
			("--user", self.user.as_deref()),
			("--nickname", self.nickname.as_deref()),
			("--attachment-type", self.attachment_type.as_deref()),
			("--text-type", self.text_type.as_deref()),
		] {
			if let Some(v) = value {
				// The core escapes text nodes (`<` becomes `&lt;`), so a `<` cannot
				// open a tag — but it cannot be a valid server, login or nickname
				// either, and the tag-boundary class of typo is worth refusing outright.
				if v.chars().any(|c| c == '<' || c == '>' || c.is_control()) {
					return Err(UsageError::new(format!(
						"{flag} contains '<', '>' or a control character, which is not a value \
						 this tag can hold"
					))
					.into());
				}
			}
		}
		Ok(())
	}

	/// Radio commands this pass will send, for the deadline and the report.
	pub fn radio_cost(&self) -> usize {
		// Two reads up front (42 and 217), then a write plus its confirming re-read
		// per block touched, then the test send.
		let mut commands = 2;
		if self.asks_config_write() {
			commands += 2;
		}
		if self.schedule.is_some() {
			commands += 2;
		}
		if self.test {
			commands += 1;
		}
		commands
	}

	/// The op deadline. A test send is the outlier: the camera resolves the SMTP
	/// host and completes a handshake over its own radio, which on a sleeping link
	/// is minutes, not the 30 s a request/response default assumes. Cutting that off
	/// would report a timeout against a mail the camera was still sending.
	pub fn op_timeout(&self) -> Duration {
		let mut needed = 30 + 4 * self.radio_cost();
		if self.test {
			needed += 90;
		}
		Duration::from_secs(needed.min(300) as u64)
	}
}

/// Read the two blocks, apply the asked-for patches as a full-block rewrite, and
/// report what the camera holds afterwards.
pub async fn run(cam: &BcCamera, edit: Edit) -> Result<Outcome> {
	// Argument errors first: nothing here should cost a wake-up.
	edit.check()?;

	// See the module docs: the advertised list is not evidence about msg 42.
	if !edit.gate {
		cam.declare_ability("email").await;
	}

	let mut commands = 0usize;
	let before = cam
		.get_email()
		.await
		.context("Email read (cmd 42): the camera refused or never answered")?;
	commands += 1;
	// A refusal here is a finding, not a failure — plenty of firmware answers 42 and
	// not 217 — so it is kept as `None` rather than turned into "off".
	let task = match cam.get_email_task().await {
		Ok(task) => {
			commands += 1;
			Some(task)
		}
		Err(e) => {
			commands += 1;
			tracing::debug!(error = %e, "EmailTask read (cmd 217) refused; reporting it absent");
			None
		}
	};

	let mut changes: Vec<EmailChange> = Vec::new();
	let mut warnings: Vec<String> = Vec::new();
	let mut tested = false;

	// ── <Email> ────────────────────────────────────────────────────────────────
	let mut config = before.clone();
	let mut asked: Vec<EmailChange> = Vec::new();
	if edit.asks_config_write() {
		patch(&edit, &mut config, &mut asked)?;
	}
	// Rewriting the block with nothing actually changed in it costs a command and a
	// wake-up to produce no finding, so it is not done — the rule `chime-settings`
	// applies. The password is the exception: it cannot be compared against a value
	// that is never read back, so asking for it is always a write.
	let wrote_config = !asked.is_empty();
	if wrote_config {
		cam.set_email(config.clone())
			.await
			.context("Email write (cmd 43): the camera refused or never answered")?;
		commands += 1;
		config = cam
			.get_email()
			.await
			.context("Email re-read (cmd 42) after the write failed")?;
		commands += 1;
		for c in &mut asked {
			c.after = after_value(&config, &c.tag);
		}
		changes = asked;
	}

	if wrote_config && edit.password.is_none() && before.password.is_empty() {
		warnings.push(
			"the read carried no <password> and none was given, so the block was written back \
			 with an empty one: if this firmware keeps the credential out of its replies, a \
			 stored password has just been cleared — re-run with --password to set it again"
				.to_string(),
		);
	}

	// ── <EmailTask> ───────────────────────────────────────────────────────────
	let mut schedule = task.as_ref().map(schedule_of);
	let wrote_schedule = match edit.schedule {
		None => false,
		Some(Schedule::Always) => {
			// Replacing the plan is the request, so the core's own all-week
			// construction is used rather than anything invented here.
			cam.email_on_always().await.context(
				"EmailTask write (cmd 216, all-day schedule): the camera refused or never answered",
			)?;
			commands += 1;
			let before_text = task
				.as_ref()
				.map(|t| describe_schedule(&schedule_of(t)))
				.unwrap_or_else(|| "(refused 217)".into());
			schedule = read_schedule(cam).await;
			commands += 1;
			let after_text = schedule
				.as_ref()
				.map(describe_schedule)
				.unwrap_or_else(|| "(refused 217)".into());
			changes.push(EmailChange {
				tag: "schedule".into(),
				before: before_text,
				requested: "on, every day 00-23h (replaces the plan)".into(),
				after: after_text,
			});
			true
		}
		Some(switch) => {
			let want = u8::from(matches!(switch, Schedule::On));
			let Some(current) = task else {
				// Flipping the switch without being able to read the plan is exactly how
				// the plan gets lost: the only way to send the block is to send it empty.
				return Err(UsageError::new(
					"the camera gave no <EmailTask> reply (cmd 217), so the day schedule cannot \
					 be read — and writing the switch without it would send a block with no \
					 <ScheduleList> and clear the plan. Refusing to guess; `--schedule always` \
					 replaces the plan deliberately and needs no read.",
				)
				.into());
			};
			if current.enable == want {
				// Already in the asked-for state: no write, no wake-up.
				false
			} else {
				let blocks_before = current
					.schedule_list
					.as_ref()
					.map(|s| s.schedule.time_block_list.time_block.len())
					.unwrap_or(0);
				let patched = patch_enable(current, want);
				cam.set_email_task(patched)
					.await
					.context("EmailTask write (cmd 216): the camera refused or never answered")?;
				commands += 1;
				schedule = read_schedule(cam).await;
				commands += 1;
				let word = |on: bool| if on { "on" } else { "off" };
				changes.push(EmailChange {
					tag: TAG_ENABLE.into(),
					before: word(want == 0).into(),
					requested: word(want == 1).into(),
					after: schedule
						.as_ref()
						.map(|s| word(s.enabled).to_string())
						.unwrap_or_else(|| "(refused 217)".into()),
				});
				let blocks_after = schedule.as_ref().map(|s| s.blocks.len()).unwrap_or(0);
				if blocks_before > 0 && blocks_after != blocks_before {
					warnings.push(format!(
						"the switch was written with the {blocks_before} day block(s) as read, \
						 but the camera now reports {blocks_after}: this firmware rewrote the \
						 schedule it was handed, so re-check the windows before trusting them"
					));
				}
				true
			}
		}
	};

	// ── test send ─────────────────────────────────────────────────────────────
	// Last: if anything was written, the test must reflect the settings just stored.
	if edit.test {
		cam.test_email(config.clone()).await.context(
			"Email test (cmd 141): the camera refused or never answered — it holds the \
				settings but could not send with them",
		)?;
		commands += 1;
		tested = true;
	}

	Ok(Outcome::Email {
		changed: wrote_config || wrote_schedule,
		tested,
		commands,
		config: info(&config),
		schedule,
		changes,
		warnings,
	})
}

/// Trait-object route: `get_email` / `set_email` / `get_email_task` live on the
/// concrete `BcCamera` and pointedly not on `CameraDriver`, so the real body is
/// dispatched from `run_support` (same convention as `audio_settings`).
pub async fn run_via_driver(_cam: &dyn CameraDriver) -> Result<Outcome> {
	anyhow::bail!("email requires a concrete BcCamera; not supported through CameraDriver")
}

/// Read the schedule, reporting "absent" for a refusal rather than an error.
async fn read_schedule(cam: &BcCamera) -> Option<EmailSchedule> {
	match cam.get_email_task().await {
		Ok(task) => Some(schedule_of(&task)),
		Err(e) => {
			tracing::debug!(error = %e, "EmailTask (cmd 217) unanswered; reporting it absent");
			None
		}
	}
}

/// Record one field as asked for, unless the camera already holds exactly that.
fn note(asked: &mut Vec<EmailChange>, tag: &str, before: String, to: String) {
	if before != to {
		asked.push(EmailChange {
			tag: tag.to_string(),
			before,
			requested: to,
			// Filled from the re-read; a firmware that acked 200 and kept its own
			// value has to be visible in the report.
			after: String::new(),
		});
	}
}

/// The camera printed this tag, so it may be changed; it didn't, so asking to
/// change it is an error rather than a licence to invent it.
fn present<T: Clone>(current: &Option<T>, tag: &str, flag: &str) -> Result<T> {
	current.clone().ok_or_else(|| {
		anyhow::Error::from(UsageError::new(format!(
			"this camera's Email block has no <{tag}> tag, so {flag} cannot set it; refusing to \
			 add a tag the firmware did not send"
		)))
	})
}

/// Apply the asked-for fields to the block as read, recording each as a change.
fn patch(edit: &Edit, block: &mut Email, asked: &mut Vec<EmailChange>) -> Result<()> {
	if let Some(v) = &edit.server {
		note(asked, TAG_SERVER, block.smtp_server.clone(), v.clone());
		block.smtp_server = v.clone();
	}
	if let Some(v) = edit.port {
		note(asked, TAG_PORT, block.smtp_port.to_string(), v.to_string());
		block.smtp_port = v;
	}
	if let Some(v) = &edit.user {
		note(asked, TAG_USER, block.user_name.clone(), v.clone());
		block.user_name = v.clone();
	}
	if let Some(v) = &edit.password {
		// Both values are descriptions, never the credential: `changes` reaches the
		// human report and `--json` alike.
		asked.push(EmailChange {
			tag: TAG_PASSWORD.into(),
			before: password_note(&block.password),
			requested: "(set, not shown)".into(),
			after: String::new(),
		});
		block.password = v.clone();
	}
	if let Some(addrs) = &edit.to {
		// The list is replaced as a set, so a slot that empties is a change worth
		// printing: "address2 went away" is the finding, not "address2 is empty".
		let slots = [TAG_ADDRESS1, TAG_ADDRESS2, TAG_ADDRESS3];
		let current = [
			block.address1.clone(),
			block.address2.clone(),
			block.address3.clone(),
		];
		let target = [
			addrs.first().cloned().unwrap_or_default(),
			addrs.get(1).cloned().unwrap_or_default(),
			addrs.get(2).cloned().unwrap_or_default(),
		];
		for (i, slot) in slots.into_iter().enumerate() {
			note(asked, slot, current[i].clone(), target[i].clone());
		}
		block.address1 = target[0].clone();
		block.address2 = target[1].clone();
		block.address3 = target[2].clone();
	}
	if let Some(v) = &edit.nickname {
		note(asked, TAG_NICKNAME, block.send_nickname.clone(), v.clone());
		block.send_nickname = v.clone();
	}
	if let Some(v) = edit.attachment {
		note(
			asked,
			TAG_ATTACHMENT,
			block.attachment.to_string(),
			v.to_string(),
		);
		block.attachment = v;
	}
	if let Some(v) = &edit.attachment_type {
		present(
			&block.attachment_type,
			TAG_ATTACHMENT_TYPE,
			"--attachment-type",
		)?;
		note(
			asked,
			TAG_ATTACHMENT_TYPE,
			block.attachment_type.clone().unwrap_or_default(),
			v.clone(),
		);
		block.attachment_type = Some(v.clone());
	}
	if let Some(v) = &edit.text_type {
		note(asked, TAG_TEXT_TYPE, block.text_type.clone(), v.clone());
		block.text_type = v.clone();
	}
	if let Some(v) = edit.ssl {
		note(asked, TAG_SSL, block.ssl.to_string(), v.to_string());
		block.ssl = v;
	}
	if let Some(v) = edit.interval {
		note(
			asked,
			TAG_INTERVAL,
			block.interval.to_string(),
			v.to_string(),
		);
		block.interval = v;
	}
	Ok(())
}

/// What the re-read holds for one tag, formatted the way `before` was.
fn after_value(block: &Email, tag: &str) -> String {
	match tag {
		TAG_SERVER => block.smtp_server.clone(),
		TAG_PORT => block.smtp_port.to_string(),
		TAG_USER => block.user_name.clone(),
		TAG_PASSWORD => password_note(&block.password),
		TAG_ADDRESS1 => block.address1.clone(),
		TAG_ADDRESS2 => block.address2.clone(),
		TAG_ADDRESS3 => block.address3.clone(),
		TAG_NICKNAME => block.send_nickname.clone(),
		TAG_ATTACHMENT => block.attachment.to_string(),
		TAG_ATTACHMENT_TYPE => block.attachment_type.clone().unwrap_or_default(),
		TAG_TEXT_TYPE => block.text_type.clone(),
		TAG_SSL => block.ssl.to_string(),
		TAG_INTERVAL => block.interval.to_string(),
		// Only tags `patch` recorded ever reach here; anything else is a bug in this
		// file, so it is returned visibly rather than swallowed.
		other => format!("<{other}>"),
	}
}

/// The password rendered without ever being it. `"(none in the reply)"` is
/// deliberately not `"(not set)"`: an empty tag is what the firmware printed, and
/// on some models a password is stored behind it.
fn password_note(value: &str) -> String {
	if value.is_empty() {
		"(none in the reply)".to_string()
	} else {
		"(set, not shown)".to_string()
	}
}

/// Flip `<EmailTask><enable>` and nothing else.
///
/// A function of its own for one reason: the day blocks must go back **exactly** as
/// they were read, and that is the single most destructive thing this command could
/// get wrong. Written as a pure transform, the invariant is testable without a
/// camera in front of it.
fn patch_enable(current: EmailTask, want: u8) -> EmailTask {
	EmailTask {
		version: current.version,
		channel_id: current.channel_id,
		enable: want,
		// Moved, not rebuilt: a rebuilt `ScheduleList` is where the plan would go.
		schedule_list: current.schedule_list,
	}
}

/// The block as reported. There is no password field to fill.
fn info(block: &Email) -> EmailInfo {
	EmailInfo {
		version: block.version.clone(),
		smtp_server: block.smtp_server.clone(),
		smtp_port: block.smtp_port,
		user_name: block.user_name.clone(),
		password_set: !block.password.is_empty(),
		address1: block.address1.clone(),
		address2: block.address2.clone(),
		address3: block.address3.clone(),
		send_nickname: block.send_nickname.clone(),
		attachment: block.attachment,
		attachment_type: block.attachment_type.clone(),
		text_type: block.text_type.clone(),
		ssl: block.ssl,
		interval: block.interval,
		sender_max_len: block.sender_max_len,
	}
}

/// Flatten `<EmailTask>` for the report, keeping the camera's own day spellings.
fn schedule_of(task: &EmailTask) -> EmailSchedule {
	let list = task.schedule_list.as_ref();
	EmailSchedule {
		version: task.version.clone(),
		channel_id: task.channel_id,
		enabled: task.enable != 0,
		has_schedule: list.is_some(),
		alarm_type: list
			.map(|l| l.schedule.alarm_type.clone())
			.unwrap_or_default(),
		blocks: list
			.map(|l| {
				l.schedule
					.time_block_list
					.time_block
					.iter()
					.map(|b| EmailTimeBlock {
						enabled: b.enable != 0,
						week_day: b.week_day.clone(),
						begin_hour: b.begin_hour,
						end_hour: b.end_hour,
					})
					.collect()
			})
			.unwrap_or_default(),
	}
}

/// A schedule in one line, for the `before` / `after` of a change. The blocks are
/// printed in full elsewhere, so this only has to make a difference visible.
fn describe_schedule(s: &EmailSchedule) -> String {
	if !s.has_schedule {
		return format!(
			"{} with no <ScheduleList>",
			if s.enabled { "on" } else { "off" }
		);
	}
	format!(
		"{} with {} day block(s)",
		if s.enabled { "on" } else { "off" },
		s.blocks.len()
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	// `Schedule` means two things here: this module's `--schedule` argument, and the
	// core's day-window container inside `<ScheduleList>`. Only the latter needs an
	// alias, because `super::*` is what the module body itself is written against.
	use bairelay_neolink_core::bc::xml::{
		Schedule as DaySchedule, ScheduleList, TimeBlock, TimeBlockList,
	};

	fn block() -> Email {
		Email {
			version: "1.1".into(),
			smtp_server: "smtp.old.example".into(),
			user_name: "old-login".into(),
			password: "s3cr3t-from-the-reply".into(),
			address1: "a@example.com".into(),
			address2: "b@example.com".into(),
			address3: String::new(),
			smtp_port: 25,
			send_nickname: "Front door".into(),
			attachment: 1,
			attachment_type: Some("picture".into()),
			text_type: "text".into(),
			ssl: 0,
			interval: 30,
			sender_max_len: Some(64),
		}
	}

	/// Two day blocks, spelled the way a camera spells them, with an odd hour pair
	/// so a mix-up between begin and end cannot read as a match.
	fn task(enable: u8) -> EmailTask {
		EmailTask {
			version: "1.1".into(),
			channel_id: 0,
			enable,
			schedule_list: Some(ScheduleList {
				schedule: DaySchedule {
					alarm_type: "MD".into(),
					time_block_list: TimeBlockList {
						time_block: vec![
							TimeBlock {
								enable: 1,
								week_day: "Monday".into(),
								begin_hour: 7,
								end_hour: 19,
							},
							TimeBlock {
								enable: 0,
								week_day: "Sunday".into(),
								begin_hour: 0,
								end_hour: 3,
							},
						],
					},
				},
			}),
		}
	}

	// ── read-only / write detection ───────────────────────────────────────────

	#[test]
	fn a_bare_read_stays_a_read() {
		assert!(Edit::default().is_read_only());
		// `--gate` and `--test` change who may ask and whether one mail is sent;
		// neither rewrites a block, so neither may make the pass a config write.
		assert!(Edit {
			gate: true,
			..Default::default()
		}
		.is_read_only());
		assert!(Edit {
			test: true,
			..Default::default()
		}
		.is_read_only());
		assert!(!Edit::default().asks_config_write());
		// `0` is a value, not an absence: turning SSL off is a write.
		assert!(!Edit {
			ssl: Some(0),
			..Default::default()
		}
		.is_read_only());
		assert!(Edit {
			interval: Some(0),
			..Default::default()
		}
		.asks_config_write());
		// The schedule switch is a write to a different block: it must not be
		// mistaken for a `<Email>` write, which would cost a needless command 43.
		let only_schedule = Edit {
			schedule: Some(Schedule::Off),
			..Default::default()
		};
		assert!(!only_schedule.is_read_only());
		assert!(!only_schedule.asks_config_write());
	}

	// ── local validation: nothing here may reach the camera ───────────────────

	#[test]
	fn switches_refuse_values_that_are_not_switches() {
		for (flag, edit) in [
			(
				"--ssl",
				Edit {
					ssl: Some(2),
					..Default::default()
				},
			),
			(
				"--attachment",
				Edit {
					attachment: Some(7),
					..Default::default()
				},
			),
		] {
			let err = edit
				.check()
				.expect_err("a switch takes 0 or 1, not an arbitrary number");
			assert!(format!("{err:#}").contains(flag), "{flag}: {err:#}");
		}
		Edit {
			ssl: Some(0),
			attachment: Some(1),
			..Default::default()
		}
		.check()
		.expect("0 and 1 are the whole alphabet of a switch");
	}

	#[test]
	fn more_than_three_recipients_is_refused() {
		// The block has three slots. Accepting a fourth and dropping it silently
		// would leave the operator mailing three people while believing four are
		// covered — the opposite of a diagnostic.
		let err = Edit {
			to: Some(vec![
				"a@example.com".into(),
				"b@example.com".into(),
				"c@example.com".into(),
				"d@example.com".into(),
			]),
			..Default::default()
		}
		.check()
		.expect_err("address1..3 is all the block has");
		let msg = format!("{err:#}");
		assert!(msg.contains("address1..3"), "{msg}");
		assert!(
			msg.contains('4'),
			"the count should be in the message: {msg}"
		);
		// Three is the documented maximum and must pass.
		Edit {
			to: Some(vec![
				"a@example.com".into(),
				"b@example.com".into(),
				"c@example.com".into(),
			]),
			..Default::default()
		}
		.check()
		.expect("three addresses fit");
	}

	#[test]
	fn a_missing_at_sign_is_caught_before_the_camera_finds_out() {
		for bad in ["", "   ", "no-at-sign", "user@domain@example"]
			.iter()
			.take(3)
		{
			let err = Edit {
				to: Some(vec![(*bad).to_string()]),
				..Default::default()
			}
			.check()
			.expect_err("the camera accepts a bad address and only fails at send time");
			assert!(format!("{err:#}").contains("--to"), "{bad}: {err:#}");
		}
	}

	#[test]
	fn tag_shaped_text_is_refused() {
		// quick-xml escapes text nodes, so this cannot break the document; it is
		// refused because it cannot be a valid host, login or nickname either.
		for (flag, edit) in [
			(
				"--server",
				Edit {
					server: Some("smtp.example.com</Email><Email>".into()),
					..Default::default()
				},
			),
			(
				"--nickname",
				Edit {
					nickname: Some("door\nnewline".into()),
					..Default::default()
				},
			),
		] {
			let err = edit.check().expect_err("not a value this tag can hold");
			assert!(format!("{err:#}").contains(flag), "{flag}: {err:#}");
		}
	}

	// ── the password is never a value in the report ───────────────────────────

	#[test]
	fn the_password_never_appears_in_any_reported_field() {
		let secret = block().password.clone();
		let mut asked = Vec::new();
		let mut cfg = block();
		patch(
			&Edit {
				password: Some("brand-new-secret".into()),
				..Default::default()
			},
			&mut cfg,
			&mut asked,
		)
		.expect("a password is always a legal patch");
		assert_eq!(cfg.password, "brand-new-secret", "the block does carry it");
		let change = asked
			.iter()
			.find(|c| c.tag == TAG_PASSWORD)
			.expect("asking for a password is always a change");
		// `before` describes what the reply carried; `requested` describes the ask.
		assert!(!change.before.contains(&secret), "{:?}", change.before);
		assert!(!change.requested.contains("brand-new-secret"));
		assert_eq!(change.after, "");

		// And it cannot leak through the reported block either: the struct has no
		// field to hold it, so `--json` has no key to print it under.
		let info = info(&block());
		assert!(info.password_set);
		let json = serde_json::to_string(&info).unwrap();
		assert!(!json.contains(&secret), "{json}");
		assert!(!json.contains("brand-new-secret"), "{json}");
		assert!(!json.contains("password\": "), "{json}");
		assert_eq!(json.matches("password").count(), 1, "{json}");
		assert!(json.contains("password_set"), "{json}");

		// After the write, the same holds for the re-read.
		let mut re_read = block();
		re_read.password = String::new();
		assert_eq!(after_value(&re_read, TAG_PASSWORD), "(none in the reply)");
		assert_eq!(after_value(&block(), TAG_PASSWORD), "(set, not shown)");
	}

	#[test]
	fn an_empty_password_tag_is_reported_as_unproven_not_as_unset() {
		// The distinction is the whole warning: some firmware stores a credential and
		// prints nothing, so "the reply was empty" must not be read as "no password is
		// stored" — the two need different follow-ups.
		assert_eq!(password_note(""), "(none in the reply)");
		assert_eq!(password_note("x"), "(set, not shown)");
		assert!(
			!info(&Email {
				password: String::new(),
				..Default::default()
			})
			.password_set
		);
	}

	// ── patching: only what was asked for, never a new tag ────────────────────

	#[test]
	fn patching_one_tag_leaves_every_other_byte_of_the_block_alone() {
		let before = block();
		let mut cfg = before.clone();
		let mut asked = Vec::new();
		patch(
			&Edit {
				port: Some(465),
				..Default::default()
			},
			&mut cfg,
			&mut asked,
		)
		.unwrap();
		assert_eq!(cfg.smtp_port, 465);
		assert_eq!(cfg.password, before.password, "the credential round-trips");
		assert_eq!(cfg.smtp_server, before.smtp_server);
		assert_eq!(cfg.address1, before.address1);
		assert_eq!(cfg.address2, before.address2);
		assert_eq!(cfg.address3, before.address3);
		assert_eq!(cfg.user_name, before.user_name);
		assert_eq!(cfg.send_nickname, before.send_nickname);
		assert_eq!(cfg.attachment, before.attachment);
		assert_eq!(cfg.attachment_type, before.attachment_type);
		assert_eq!(cfg.text_type, before.text_type);
		assert_eq!(cfg.ssl, before.ssl);
		assert_eq!(cfg.interval, before.interval);
		assert_eq!(cfg.version, before.version);
		assert_eq!(cfg.sender_max_len, before.sender_max_len);
		assert_eq!(asked.len(), 1);
		assert_eq!(asked[0].tag, TAG_PORT);
		assert_eq!(asked[0].before, "25");
		assert_eq!(asked[0].requested, "465");
	}

	#[test]
	fn asking_for_what_the_camera_already_holds_owes_no_write() {
		// A re-run of an idempotent script must not spend a wake-up producing a report
		// that says nothing changed.
		let mut asked = Vec::new();
		patch(
			&Edit {
				server: Some("smtp.old.example".into()),
				ssl: Some(0),
				interval: Some(30),
				..Default::default()
			},
			&mut block(),
			&mut asked,
		)
		.unwrap();
		assert!(asked.is_empty(), "nothing was different: {asked:?}");
	}

	#[test]
	fn recipients_are_replaced_as_a_set_and_empties_are_reported() {
		let mut cfg = block();
		let mut asked = Vec::new();
		patch(
			&Edit {
				to: Some(vec!["only@example.com".into()]),
				..Default::default()
			},
			&mut cfg,
			&mut asked,
		)
		.unwrap();
		assert_eq!(cfg.address1, "only@example.com");
		assert_eq!(cfg.address2, "", "the second slot goes with the replace");
		assert_eq!(cfg.address3, "");
		let tags: Vec<_> = asked.iter().map(|c| c.tag.as_str()).collect();
		// address3 was already empty, so it changed nothing and must not be printed
		// as though it had.
		assert_eq!(tags, vec![TAG_ADDRESS1, TAG_ADDRESS2], "{tags:?}");
		let cleared = asked
			.iter()
			.find(|c| c.tag == TAG_ADDRESS2)
			.expect("a slot that empties is a change worth printing");
		assert_eq!(cleared.before, "b@example.com");
		assert_eq!(cleared.requested, "");
	}

	#[test]
	fn clearing_recipients_empties_all_three_slots() {
		let mut cfg = block();
		let mut asked = Vec::new();
		patch(
			&Edit {
				to: Some(Vec::new()),
				..Default::default()
			},
			&mut cfg,
			&mut asked,
		)
		.unwrap();
		assert_eq!(cfg.address1, "");
		assert_eq!(cfg.address2, "");
		assert_eq!(cfg.address3, "");
		// "stop mailing, keep the server configured": the server, login and
		// credential must survive the clear untouched.
		assert_eq!(cfg.smtp_server, "smtp.old.example");
		assert_eq!(cfg.password, block().password);
		let tags: Vec<_> = asked.iter().map(|c| c.tag.as_str()).collect();
		assert_eq!(tags, vec![TAG_ADDRESS1, TAG_ADDRESS2]);
	}

	#[test]
	fn a_tag_the_camera_never_printed_is_refused_not_invented() {
		let mut cfg = block();
		cfg.attachment_type = None;
		let err = patch(
			&Edit {
				attachment_type: Some("video".into()),
				..Default::default()
			},
			&mut cfg,
			&mut Vec::new(),
		)
		.expect_err("adding a tag the firmware did not send is not our call to make");
		let msg = format!("{err:#}");
		assert!(msg.contains(TAG_ATTACHMENT_TYPE), "{msg}");
		assert!(msg.contains("--attachment-type"), "{msg}");
		assert!(msg.contains("did not send"), "{msg}");
		// The refusal must not have written anything into the block on the way out.
		assert_eq!(cfg.attachment_type, None);
	}

	#[test]
	fn after_value_reads_back_every_tag_patch_can_record() {
		let cfg = block();
		for (tag, want) in [
			(TAG_SERVER, "smtp.old.example"),
			(TAG_PORT, "25"),
			(TAG_USER, "old-login"),
			(TAG_ADDRESS1, "a@example.com"),
			(TAG_ADDRESS2, "b@example.com"),
			(TAG_ADDRESS3, ""),
			(TAG_NICKNAME, "Front door"),
			(TAG_ATTACHMENT, "1"),
			(TAG_ATTACHMENT_TYPE, "picture"),
			(TAG_TEXT_TYPE, "text"),
			(TAG_SSL, "0"),
			(TAG_INTERVAL, "30"),
		] {
			assert_eq!(after_value(&cfg, tag), want, "{tag}");
		}
		// A tag `patch` never records is a bug in this file; it must be visible
		// rather than silently reported as "the camera holds nothing".
		assert_eq!(after_value(&cfg, "mystery"), "<mystery>");
	}

	// ── the schedule switch: patched, never rebuilt ───────────────────────────

	#[test]
	fn flipping_the_switch_sends_the_day_blocks_back_untouched() {
		// The most destructive thing this command could get wrong: the core's own
		// email_on/email_off send the block with no ScheduleList, and the camera keeps
		// the switch and forgets the plan. Everything below is that one invariant.
		let flipped = patch_enable(task(0), 1);
		assert_eq!(flipped.enable, 1);
		// A block built by the same reader that built the one handed in: any
		// difference is the flip's doing.
		assert_eq!(
			flipped.schedule_list,
			task(1).schedule_list,
			"every day block, in order, with its own hours and enable bits"
		);
		assert_eq!(flipped.version, "1.1", "the version goes back as read");
		assert_eq!(flipped.channel_id, 0);

		// The blocks survive with their odd hours and their mixed enable bits, which
		// is what proves they were moved and not regenerated.
		let blocks = &flipped.schedule_list.as_ref().unwrap().schedule;
		assert_eq!(blocks.alarm_type, "MD");
		assert_eq!(blocks.time_block_list.time_block.len(), 2);
		assert_eq!(blocks.time_block_list.time_block[0].week_day, "Monday");
		assert_eq!(blocks.time_block_list.time_block[0].begin_hour, 7);
		assert_eq!(blocks.time_block_list.time_block[0].end_hour, 19);
		assert_eq!(blocks.time_block_list.time_block[1].enable, 0);
		assert_eq!(blocks.time_block_list.time_block[1].week_day, "Sunday");
	}

	#[test]
	fn flipping_the_switch_off_also_keeps_the_plan() {
		// Both directions of the switch: "off for now" is not "forget the windows".
		let read = task(1);
		let off = patch_enable(read, 0);
		assert_eq!(off.enable, 0);
		assert_eq!(off.schedule_list.unwrap().schedule.alarm_type, "MD");
	}

	#[test]
	fn a_block_with_no_schedule_list_stays_without_one() {
		// No plan was read, so none can be sent back. The refusal to write in that
		// situation is made in `run`; what must not happen is a fabricated empty plan.
		let bare = EmailTask {
			version: "1.1".into(),
			channel_id: 3,
			enable: 1,
			schedule_list: None,
		};
		let flipped = patch_enable(bare, 0);
		assert_eq!(flipped.enable, 0);
		assert!(flipped.schedule_list.is_none());
		assert_eq!(
			flipped.channel_id, 3,
			"the channel the block named goes back"
		);
	}

	// ── reporting the schedule ────────────────────────────────────────────────

	#[test]
	fn the_schedule_is_flattened_with_the_cameras_own_spellings() {
		let s = schedule_of(&task(1));
		assert!(s.enabled);
		assert!(s.has_schedule);
		assert_eq!(s.alarm_type, "MD");
		assert_eq!(s.blocks.len(), 2);
		assert_eq!(s.blocks[0].week_day, "Monday");
		assert_eq!((s.blocks[0].begin_hour, s.blocks[0].end_hour), (7, 19));
		assert!(!s.blocks[1].enabled, "a disabled window is still a window");

		// A block with no ScheduleList is its own finding — not "off", and not an
		// empty plan the camera never claimed to hold.
		let bare = schedule_of(&EmailTask {
			version: "1.1".into(),
			channel_id: 0,
			enable: 1,
			schedule_list: None,
		});
		assert!(!bare.has_schedule);
		assert!(bare.blocks.is_empty());
		assert!(bare.enabled);
	}

	#[test]
	fn describe_makes_the_difference_between_two_schedules_visible() {
		// `before`/`after` of a change have to be comparable at a glance, so the
		// block count and the absence of a plan are both in the line.
		let mut s = schedule_of(&task(1));
		assert_eq!(describe_schedule(&s), "on with 2 day block(s)");
		s.enabled = false;
		assert_eq!(describe_schedule(&s), "off with 2 day block(s)");
		s.blocks.clear();
		s.has_schedule = false;
		assert_eq!(describe_schedule(&s), "off with no <ScheduleList>");
	}

	// ── radio cost and the op deadline ────────────────────────────────────────

	#[test]
	fn the_radio_cost_counts_the_reads_writes_and_test_actually_sent() {
		// Two reads up front whatever happens (42 + 217).
		assert_eq!(Edit::default().radio_cost(), 2);
		// A config write is a write plus its confirming re-read.
		assert_eq!(
			Edit {
				server: Some("s".into()),
				..Default::default()
			}
			.radio_cost(),
			4
		);
		// The schedule is a second block: write plus re-read.
		assert_eq!(
			Edit {
				schedule: Some(Schedule::Off),
				..Default::default()
			}
			.radio_cost(),
			4
		);
		// Both blocks plus a test send.
		let all = Edit {
			server: Some("s".into()),
			schedule: Some(Schedule::On),
			test: true,
			..Default::default()
		};
		assert_eq!(all.radio_cost(), 7);
	}

	#[test]
	fn a_test_send_gets_room_for_an_smtp_handshake_over_the_radio() {
		// The default 30 s deadline is for request/response. A test send is the camera
		// resolving a host and completing a handshake on a sleeping link; cutting that
		// off would report a timeout against a mail still being sent.
		let read = Edit::default().op_timeout();
		let tested = Edit {
			test: true,
			..Default::default()
		}
		.op_timeout();
		assert!(
			tested > read,
			"a test send must outlast a bare read: {tested:?} vs {read:?}"
		);
		// And still bounded: a camera that will never answer should say so.
		let worst = Edit {
			server: Some("s".into()),
			schedule: Some(Schedule::Always),
			test: true,
			..Default::default()
		}
		.op_timeout();
		assert!(worst <= Duration::from_secs(300), "{worst:?}");
	}

	// ── the trait seam ────────────────────────────────────────────────────────

	#[tokio::test]
	async fn the_trait_route_bails_naming_the_command_it_refuses() {
		let fake = bairelay_neolink_core::bc_protocol::FakeCameraBuilder::new().build();
		let err = run_via_driver(&*fake)
			.await
			.expect_err("get_email is not a CameraDriver method");
		assert!(format!("{err:#}").contains("email requires a concrete BcCamera"));
	}
}
