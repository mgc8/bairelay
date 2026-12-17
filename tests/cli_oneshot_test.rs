//! Hardware-free subprocess tests for the one-shot CLI
//! subcommands. Each test drives the real `bairelay` binary via
//! `assert_cmd` and exercises a failure path that does not touch the
//! network or any camera.

use assert_cmd::Command;
use predicates::prelude::*;

#[test]
fn missing_config_file_exits_2() {
	// Missing config file is a usage mistake (operator pointed `-c` at
	// nothing), not a malformed config. Mirrors `check-config`'s
	// EXIT_USAGE mapping and the table in docs/architecture.md §
	// Error handling.
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["battery", "-c", "/nonexistent.toml", "cam"])
		.assert()
		.code(2);
}

#[test]
fn unknown_camera_name_exits_2() {
	// Unknown camera name is an operator typo (usage), not a malformed
	// config. EXIT_USAGE = 2 per docs/architecture.md § Error handling.
	let tmp = tempfile::NamedTempFile::new().unwrap();
	std::fs::write(
		tmp.path(),
		r#"
bind = "0.0.0.0"
[[cameras]]
name = "driveway"
username = "admin"
password = "x"
address = "192.168.1.1:9000"
"#,
	)
	.unwrap();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["battery", "-c"])
		.arg(tmp.path())
		.arg("not-a-real-camera")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("not-a-real-camera"));
}

#[test]
fn snapshot_json_without_output_exits_2() {
	// Pre-flight usage check must fire BEFORE the config read. Prove
	// this by pointing -c at a nonexistent path — if the ordering
	// regresses, we'd see exit 3 (config) instead of exit 2 (usage).
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["--json", "snapshot", "-c", "/nonexistent.toml", "driveway"])
		.assert()
		.code(2);
}

#[test]
fn help_lists_all_oneshot_subcommands() {
	Command::cargo_bin("bairelay")
		.unwrap()
		.arg("--help")
		.assert()
		.success()
		.stdout(
			predicate::str::contains("reboot")
				.and(predicate::str::contains("snapshot"))
				.and(predicate::str::contains("battery"))
				.and(predicate::str::contains("floodlight"))
				.and(predicate::str::contains("presets"))
				.and(predicate::str::contains("set-time"))
				.and(predicate::str::contains("version"))
				.and(predicate::str::contains("siren")),
		);
}

// ── `bairelay settings` refuses its own argument mistakes ──────────────
//
// Every one of these points `-c` at a camera address that will never answer
// (RFC 5737 TEST-NET). A bad family, leaf or value must be refused in
// milliseconds, before any connection is attempted: on a battery camera a typo
// about the operator's own command line must not cost a wake-up. A regression
// that moved the checks after the connect would turn these into a 100-second
// connect timeout and exit 4 — not exit 2 — so the exit code is the assertion
// and the elapsed time is the reason it is allowed to be cheap.

fn unreachable_camera_config() -> tempfile::NamedTempFile {
	let tmp = tempfile::NamedTempFile::new().unwrap();
	std::fs::write(
		tmp.path(),
		r#"
bind = "0.0.0.0"
[[cameras]]
name = "driveway"
username = "admin"
password = "x"
address = "192.0.2.1:9000"
"#,
	)
	.unwrap();
	tmp
}

#[test]
fn settings_unknown_family_exits_2_and_names_the_known_families() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("brightness")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("brightness"))
		.stderr(predicate::str::contains("image"));
}

/// Nothing named is not a silent no-op: the operator wanted to see something.
#[test]
fn settings_with_no_family_and_no_set_exits_2() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("nothing to do"));
}

/// The bounds are the protocol's, checked by the same validator the MQTT
/// `control/image/bright` topic uses — Home Assistant and the command line
/// cannot disagree about whether 999 is legal for a 0-255 tag.
#[test]
fn settings_out_of_range_value_exits_2_before_any_connection() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("image.bright=999")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("image.bright=999"));
}

/// Five families are read for their state and have no SET path in this bridge at
/// all. They must be refused **as read-only**, not as a bad value: telling the
/// operator to go and check "the accepted leaves and ranges" on a family with no
/// leaves to set sends them looking for something that does not exist.
///
/// Same bargain as the case above — exit 2 inside the budget of an
/// unreachable-address refusal, so nothing woke the camera on the way to saying
/// "this one I cannot write".
#[test]
fn settings_a_family_with_no_writer_says_read_only_and_exits_2() {
	let tmp = unreachable_camera_config();
	for family in ["mask", "sleep", "wifi", "battery", "ai"] {
		Command::cargo_bin("bairelay")
			.unwrap()
			.args(["settings", "-c"])
			.arg(tmp.path())
			.arg("driveway")
			.arg("--set")
			.arg(format!("{family}.enable=on"))
			.assert()
			.code(2)
			.stderr(
				predicate::str::contains(format!("{family} is read-only"))
					.and(predicate::str::contains("whatever its value"))
					// The advice that would waste their evening must not appear.
					.and(predicate::str::contains("accepted leaves").not()),
			);
	}
}

/// The other refusal still needs its own wording: on a family the bridge *can*
/// write, the bounds are the actionable part, and a blanket "read-only" message
/// there would be the same lie wearing the opposite face.
#[test]
fn settings_a_writable_family_keeps_the_bounds_advice() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("motion.sensitivity=999")
		.assert()
		.code(2)
		.stderr(
			predicate::str::contains("accepted leaves and ranges")
				.and(predicate::str::contains("is read-only").not()),
		);
}

#[test]
fn settings_unknown_leaf_exits_2() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("osd.nosuchleaf=1")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("osd.nosuchleaf"));
}

/// Two values for one leaf would make the outcome depend on argument order.
#[test]
fn settings_double_write_of_one_leaf_exits_2() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("image.bright=100")
		.arg("--set")
		.arg("image.bright=120")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("written twice"));
}

#[test]
fn settings_malformed_set_names_the_missing_piece() {
	let tmp = unreachable_camera_config();
	// No '=' at all.
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("image.bright")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("no '='"));
	// No leaf.
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["settings", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--set")
		.arg("image=130")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("names no leaf"));
}

/// The `--set` form is what writes to a camera, so the accepted spelling is
/// pinned here: a flag rename would otherwise break documented invocations
/// silently.
#[test]
fn help_lists_the_settings_and_diagnostic_commands() {
	Command::cargo_bin("bairelay")
		.unwrap()
		.arg("--help")
		.assert()
		.success()
		.stdout(
			predicate::str::contains("settings")
				.and(predicate::str::contains("ir-led"))
				.and(predicate::str::contains("time"))
				.and(predicate::str::contains("link"))
				.and(predicate::str::contains("support"))
				.and(predicate::str::contains("streams"))
				.and(predicate::str::contains("zoom")),
		);
}

/// `ir-led` takes three states, not two: `auto` is what a camera in the field
/// normally runs, so a two-value form would leave no way back from `off`.
#[test]
fn ir_led_rejects_a_state_the_firmware_does_not_have() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["ir-led", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("sometimes")
		.assert()
		.failure()
		.stderr(predicate::str::contains("possible values").or(predicate::str::contains("auto")));
}

// ── phase 2: the core capabilities the Reolink CLI does not expose ───────────
//
// These four commands (`email`, `light-schedule`, `uid`, `ping`) talk to the
// concrete `BcCamera`, so they are intercepted in `run_support` before the trait
// dispatch seam. Everything the operator can get wrong on the command line has
// to be refused there — before the camera is contacted — because the cameras
// these commands are for run on batteries: an argument typo that reaches the
// radio costs a wake-up, and on a doorbell that means the operator's phone
// buzzing for a typo of their own.

/// The distinction these tests lean on: a refused argument exits 2 (usage) and
/// never opens the connection, whereas reaching the camera and failing to reach
/// it exits 4 (connection). Asserting the code is therefore asserting the order,
/// not just the wording.
#[test]
fn email_argument_errors_exit_2_not_4_because_no_camera_is_contacted() {
	let tmp = unreachable_camera_config();
	let cases: &[(&str, &[&str])] = &[
		(
			"--to without '@' is the typo the camera would only find at send time",
			&["--to", "nope"],
		),
		(
			"a fourth address has no slot to go in",
			&[
				"--to", "a@x.com", "--to", "b@x.com", "--to", "c@x.com", "--to", "d@x.com",
			],
		),
		(
			"an empty address would mail nobody and look like a delivered alert",
			&["--to", "  "],
		),
		("--ssl is a switch, not a number", &["--ssl", "2"]),
		(
			"--attachment is a switch, not a number",
			&["--attachment", "7"],
		),
		// '<' and '>' would terminate the tag mid-block; a control character
		// cannot round-trip the protocol's own framing.
		(
			"a value the tag cannot hold is refused, not escaped",
			&["--nickname", "evi<3"],
		),
		(
			"the same applies to the server host",
			&["--server", "smtp>\n<x"],
		),
	];
	for (why, args) in cases {
		let mut cmd = Command::cargo_bin("bairelay").unwrap();
		cmd.args(["email", "-c"]).arg(tmp.path()).arg("driveway");
		cmd.args(*args);
		cmd.assert()
			.code(2)
			.stdout(predicate::str::is_empty())
			.stderr(predicate::str::contains("usage error"))
			.stderr(predicate::str::contains("Cannot contact camera").not());
		let _ = why;
	}
}

/// Two spellings of one credential is a question only the operator can answer,
/// and storing the wrong one on a camera that accepts either is worse than
/// refusing. The check runs before anything reads stdin, so this cannot hang on
/// a terminal that has nothing to give.
#[test]
fn email_refuses_two_spellings_of_the_smtp_credential() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["email", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--password")
		.arg("argv-one")
		.arg("--password-stdin")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("--password-stdin"))
		.stderr(predicate::str::contains("not both"));
}

/// `--clear-recipients` and `--to` point at the same three slots in opposite
/// directions. clap cannot tell "no `--to`" from "`--to` with nothing", which is
/// why the two flags are separate — and why their combination is refused.
#[test]
fn email_refuses_to_fill_and_empty_the_recipient_slots_at_once() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["email", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--to")
		.arg("a@x.com")
		.arg("--clear-recipients")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("--clear-recipients"));
}

/// An empty pipe is the operator forgetting to pipe anything, not "the SMTP
/// password is the empty string" — and writing `""` would clear a working
/// credential. Refused, and refused before the camera is woken.
#[test]
fn email_empty_stdin_credential_is_not_read_as_a_blank_password() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["email", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--password-stdin")
		.write_stdin("")
		.assert()
		.code(2)
		.stderr(predicate::str::contains("empty"));
}

/// The credential is a write-only field: `<Email>` carries a `<password>`, so a
/// read of the block would print the operator's mailbox password onto a terminal
/// in a shared office. Whatever path a run takes, the value must not surface in
/// stdout, stderr, or a log line — including at debug level, which is what gets
/// pasted into an issue report.
#[test]
fn email_never_prints_the_smtp_credential() {
	let tmp = unreachable_camera_config();
	for (label, extra) in [
		(
			"human output",
			vec!["--server", "smtp.example.com", "--user", "bot"],
		),
		("with a schedule switch", vec!["--schedule", "on"]),
		("with a test send", vec!["--test"]),
	] {
		let out = Command::cargo_bin("bairelay")
			.unwrap()
			.args(["email", "-c"])
			.arg(tmp.path())
			.arg("driveway")
			.arg("--password")
			.arg("SUP3R-SEKRIT")
			.args(&extra)
			.output()
			.unwrap();
		let both = format!(
			"{}{}",
			String::from_utf8_lossy(&out.stdout),
			String::from_utf8_lossy(&out.stderr)
		);
		assert!(
			!both.contains("SUP3R-SEKRIT"),
			"{label} leaked the credential: {both}"
		);
	}

	// JSON output, and the debug log an operator would attach to a bug report.
	let out = Command::cargo_bin("bairelay")
		.unwrap()
		.env("RUST_LOG", "debug")
		.args(["--json", "email", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--password")
		.arg("SUP3R-SEKRIT")
		.output()
		.unwrap();
	let both = format!(
		"{}{}",
		String::from_utf8_lossy(&out.stdout),
		String::from_utf8_lossy(&out.stderr)
	);
	assert!(!both.contains("SUP3R-SEKRIT"), "json/debug leaked: {both}");
}

/// The four new commands have to be reachable by the exact names the docs use.
/// A rename would otherwise break a working invocation with only a clap error to
/// explain it, and `--help` is where an operator looks for the spelling.
#[test]
fn help_lists_the_core_only_commands() {
	Command::cargo_bin("bairelay")
		.unwrap()
		.arg("--help")
		.assert()
		.success()
		.stdout(
			predicate::str::contains("email")
				.and(predicate::str::contains("light-schedule"))
				.and(predicate::str::contains("uid"))
				.and(predicate::str::contains("ping")),
		);
}

/// Each of the four takes a camera and nothing else (bar `email`'s flags), so
/// against a camera that cannot be reached they must reach the connection layer
/// and report it: exit 4, not 2. This is the other half of the ordering
/// assertion — an over-eager argument check would show up here as exit 2.
#[test]
fn the_four_core_only_commands_reach_the_connection_layer() {
	let tmp = unreachable_camera_config();
	for name in ["email", "light-schedule", "uid", "ping"] {
		Command::cargo_bin("bairelay")
			.unwrap()
			.args([name, "-c"])
			.arg(tmp.path())
			.arg("driveway")
			.assert()
			.code(4)
			.stderr(predicate::str::contains("Cannot contact camera"));
	}
}

/// `--schedule` is the one place where a write could silently destroy data: the
/// core's own switch helpers send a `<EmailTask>` with no `<ScheduleList>`, which
/// clears the camera's day plan. Only `always` may replace the plan, and only
/// when asked for by name — so an unrecognised word must be refused by clap
/// rather than defaulting to something.
#[test]
fn email_schedule_takes_only_the_three_words_that_mean_the_switch() {
	let tmp = unreachable_camera_config();
	Command::cargo_bin("bairelay")
		.unwrap()
		.args(["email", "-c"])
		.arg(tmp.path())
		.arg("driveway")
		.arg("--schedule")
		.arg("weekdays")
		.assert()
		.failure()
		.stderr(predicate::str::contains("always"));
}
