# Security audit

**Date:** 2026-12-23. **Code checked:** commit `f6a4d36`. **Status:** all 19 findings are fixed or explained; see "Second check".

**The auditor is an AI agent.** It did not write this code, and it tried to break it. It can miss things and it can be
wrong. This report does not replace a review by a human security professional (see the last section).

## Summary

The foundations are good: encryption, the room-code proof, file handling and the readers for untrusted data held up.
The problems are mostly in what happens *around* them: reconnecting, limits, and saving decisions.

The worst one was SA-01: a guest could make a ban disappear without any message. The descriptions below show the code as it was *before* the fixes.

| ID | Severity | Title | Status |
|---|---|---|---|
| SA-01 | High | A ban can be lost silently while a guest floods the disk queue | Fixed |
| SA-02 | Medium | After a lost connection, a guest accepts a different host without noticing | Fixed |
| SA-03 | Medium | A reconnect with a new id leaves the guest in a dead room and switches Pause off | Fixed |
| SA-04 | Medium | One Co-op guest can fill the room's table of controls for everybody | Fixed |
| SA-05 | Medium | Leaving and coming back resets a guest's speed limits | Fixed |
| SA-06 | Medium | A stranger without the code can keep the door blocked | Fixed |
| SA-07 | Low | A hostile host can skip the "take over the room's values?" question | Explained in the documents |
| SA-08 | Low | Somebody with the code can block the waiting list and ask again after Deny | Fixed |
| SA-09 | Low | A hostile host can send a guest unlimited file offers | Fixed |
| SA-10 | Low | Fingerprint 0 switches off the "right plugin?" check | Fixed |
| SA-11 | Low | A live note keeps sounding after a role change | Fixed |
| SA-12 | Low | The device number people compare is too short | Fixed |
| SA-13 | Low | The Approve button can move to another person under the mouse | Fixed |
| SA-14 | Low | A guest can crowd entries out of the security log | Fixed |
| SA-15 | Info | Others can start a recording on your PC | Fixed |
| SA-16 | Info | ADR 0010 describes a second protection that is not there | Fixed |
| SA-17 | Info | Scripts run as administrator live in a folder normal programs can change | Explained in the documents |
| SA-18 | Info | The setup guide does not mention the stronger download check | Explained in the documents |
| SA-19 | Info | Some texts promise more than the code does | Fixed |

**Severity words.** *High*: breaks an important protection. *Medium*: real harm, but needs a certain position or only
disturbs the room. *Low*: small harm or hard to use. *Info*: no direct attack, worth knowing.

## Second check (after the fixes)

**Date:** 2026-12-23. **Code checked:** commit `989e868`. **New findings:** none.

**This check was not independent.** The first audit was done by an AI agent that had not written the code. This second
check was done by the AI that led the project and wrote part of the fixes. Whoever fixes something easily misses the same
thing twice, so the review by a human expert (last section) is still needed.

What was done:

1. **All fixes were read again**, looking for ways around them.
2. **The attack programs of the first audit were run again** against the fixed code. They were changed only where needed:
   one new field, shorter waiting times, and a valid fingerprint in the attack on the table.
3. **The new regression tests ran.** Nearly all were also checked the other way round: with the fix switched off,
   the test must fail. For SA-08 the test fails only when both layers of protection are off.

| Attack | Before | Now |
|---|---|---|
| Ban during a flood (SA-01) | lost in 4 of 5 runs | kept after a restart, device refused (1 run) |
| Impostor host after a lost connection (SA-02) | accepted | not accepted, with and without Pause |
| Edits passed in 10 s by coming back (SA-05) | 120,000 | 18,750, the same as with one connection |
| Return after being removed for flooding (SA-05) | after 17 ms | refused at first |
| One guest fills the table (SA-04) | 200,000 places | stops at 25,000, an honest edit still works |
| Four fake people fill the waiting list (SA-08) | worked | stopped, each address gets a limited share |
| 5,000 offers of invented people (SA-09) | all listed | none listed |
| Fingerprint 0 moves a knob (SA-10) | yes | no |
| Note after a role change (SA-11) | kept sounding | stopped |
| Downloads by one guest (SA-14) | 5,400 in half a second | 100 in 25 s, 2 lines in the log |
| Record from outside (SA-15) | switched on | stays off |

**Limits of this check.** The attack on the door (SA-06) used one address for attacker and friend, so the friend stayed locked out there. That is
the known gap "people behind one address". The case that was fixed, a friend at *another* address, is covered by the test
`silent_connections_do_not_keep_others_out`. A caller must prove its address first, so it cannot
lock out a friend by faking their address (read, not tried).

**New since the first audit:** `mixerlink-sim hostile` attacks a real room in 24 checks, and `mixerlink-sim fuzz` feeds random
data to 24 readers for untrusted data. Six fuzz runs of 60 seconds found no crash. The programs in `fuzz/` (for the tool
`cargo-fuzz`) have never been compiled, because they need an experimental Rust version.

## Scope and method

Checked: the Rust crates, the FL Studio script, the PowerShell and installer scripts, and the GitHub workflows.
Not checked: `crates/mixerlink-sim` and `fuzz/`, because they were still being written.

* The code was read first, and documents were treated as claims to check.
* Suspicions were then tried out with small test programs. Everything ran on this PC over `127.0.0.1` (an address that
  never leaves the computer), with made-up data and the project's own **fake** FL Studio. The real one was not touched.
* Each finding says how it was shown. **Test** means that it was seen happening. **Trace** means that the code was
  followed step by step, but not run.

Some words used below:

* **Guest / host:** the host opens the room, and guests connect to that PC.
* **Hostile:** somebody who runs a changed program instead of the real MixerLink.
* **Device key:** a secret file that identifies one MixerLink installation.
* **Queue:** a waiting line for work. **Regression test:** a test that makes sure a fixed bug stays fixed.

---

## SA-01 (High): A ban can be lost silently

**What is wrong.** Saving goes through a queue with 1,024 places. When it is full, `Disk::run` throws the job away and
returns `false` (`crates/mixerlink-app/src/disk.rs:48`). Nobody looks at that answer. The ban code ignores it in
`crates/mixerlink-app/src/coordinator/room.rs:903`. "Remember" (`:949`), "Forget" (`:963`) and "Unban" (`:981`)
use the same pattern.

**Who can use it.** An approved guest, even with the Follow role, if the host offers at least one file. The guest asks
for that file again and again and says "I already have all of it". Each round costs almost nothing, but adds a line to the
host's log, and that fills the queue.

**Proof (test).** A remembered guest did this while the host clicked Ban.

| | Ban shown on screen | Ban there after a restart | Guest still remembered | Joining the next room |
|---|---|---|---|---|
| No flood (1 run) | yes | yes | no | refused as banned |
| Flood (5 runs) | yes | **no in 4 of 5** | **yes in those 4** | **let in without a question in those 4** |

Nothing on screen told the host that the ban was not saved (there is only a general line in the log file). The guest still needs the code of the new room. "Forget" and
"Unban" were traced, not run. Confidence: high.

**Impact.** The host believes that somebody is banned for good. After a restart that person can come in unasked with
their old role.

**Fix.** Never drop security decisions: give ban, forget, unban and remember their own path that waits or retries, and
show a clear message if saving fails. Also limit how often a guest may start a download, and combine repeated "file sent"
log lines.

**Regression test.** Fill the disk queue, ban a remembered guest, restart the engine. The ban must be there and the
device must be refused.

## SA-02 (Medium): A guest accepts a different host after a lost connection

**What is wrong.** The host proves its device key while joining, but the guest throws the result away
(`crates/mixerlink-net/src/joiner.rs:193`, `Step::Done { room, .. }`). On an automatic reconnect,
`crates/mixerlink-app/src/coordinator/room.rs:403` (`let_in`) compares only the guest's own id. It does not compare the
room or the host's device key.

**Who can use it.** Somebody who has the room code (a guest, or one who was kicked) **and** can answer at the host's
network address, for example by taking that address after the host's PC goes offline, or by redirecting Wi-Fi traffic.
Everybody in the room can see the needed guest id.

**Proof (test).** The first host vanished. A hand-made host with another device key and another room id took over its
address. The guest showed only "Connected again.", sent its next edit to the impostor, and the impostor's edit was written
to the fake FL Studio. Pause still worked in this case. Taking over an address on a real network was not tried.
Confidence: high.

**Impact.** The impostor sees the guest's edits, can change controls and can offer files under the host's name.
`THREAT_MODEL.md` row 2 mentions impostors only towards a *new* guest.

**Fix.** Remember the host's device key and the room id after the first join. If either differs on a reconnect, stop and
tell the user. Consider showing the host's device number when joining.

**Regression test.** Replace the host by one with the same code but another key. The guest must not enter.

## SA-03 (Medium): A reconnect with a new id leaves a dead room, and Pause is lost

**What is wrong.** If the host gives a returning guest a *new* id, `let_in` calls `end_room` (`room.rs:423`). That throws
away the message channel of the connection that was just made (`room.rs:528`). Then `enter` sets `self.paused = false`
(`room.rs:466`).

**Who can use it.** A hostile host at any time. By reading the code, it can also happen by accident when the host forgets
a device while its guest is away.

**Proof (test).** The guest showed "Joined" but received no edits and sent none. After the host closed the room, it still
showed "Joined" with two people 15 seconds later. In a second run the user had pressed Pause before, and it was off
afterwards.

**The two bugs hide each other.** Because the guest hears nothing, the lost Pause cannot be used today: the test tried to
write to the fake FL Studio and **failed**. If only the first bug is fixed, a hostile host can get around Pause. Fix both
together. Confidence: high.

**Impact.** Today the guest believes they are connected when they are not. After half a fix, "Nothing is sent or applied
until you resume" (`crates/mixerlink-ui/src/app.rs:735`) would be untrue.

**Fix.** Keep the new channel when entering again. Reset Pause only when the user starts a join.

**Regression test.** Pause, reconnect with a new id, send an edit. It must be received but not written, and closing the
room must be noticed.

## SA-04 (Medium): One Co-op guest can fill the table of controls

**What is wrong.** The host remembers at most 200,000 controls (`crates/mixerlink-sync/src/engine.rs:20`). When the table
is full, new controls are ignored (`has_room_for`, `:951`). Nothing limits one person's share, nothing checks that the
control exists in the project, and entries stay after the person is kicked.

**Who can use it.** Any Co-op guest. At the allowed 1,500 edits per second it takes about 133 seconds.

**Proof (test).** One sender filled all 200,000 places in the sync engine. After that, an honest person's edit of a new
control was not accepted. The time is calculated from the limit, not measured. Confidence: high.

**Impact.** Controls not used so far stop syncing for everybody until the room is reopened, without a message. Everybody
who joins later is also sent the whole table.

**Fix.** Limit each person's share, remove unused entries of people who were kicked, and tell the host when the table is
nearly full.

**Regression test.** Let one sender fill its share. Another sender's new control must still be accepted.

## SA-05 (Medium): Coming back resets the speed limits

**What is wrong.** Limits belong to a connection, not to a person: `crates/mixerlink-net/src/host.rs:478` creates fresh
ones each time. An approved device comes back without a question (`known_role`, `:168`), even after being thrown out for
flooding.

**Proof (test).** Edits that passed the network limit within 10 seconds:

| Behaviour | Edits passed | Joins |
|---|---|---|
| One connection | 18,750 | 1 |
| Leaving and coming back | 120,000 | 30 |

A guest removed for flooding was back after about 17 ms (this test used a shorter time limit before removal). Confidence:
high.

**Impact.** About six times the intended load on the host and, through it, on all others. By reading the code, the limits
for plugin lists (up to 4 MB each) and room snapshots reset too. That was not measured.

**Fix.** Keep the limits per device in the room. After a removal for flooding, wait before letting the device back in, or
ask the host.

**Regression test.** Reconnect repeatedly and check that the total stays near the limit for one connection.

## SA-06 (Medium): A stranger can keep the door blocked

**What is wrong.** Only 10 unproven connections may exist at once, and they are shared by everybody
(`crates/mixerlink-net/src/host.rs:775`, `accept_loop`). One address may take all of them. A connection that never says
anything is not counted as a failed try (`:562-563`), so it never leads to a lockout.

**Who can use it.** Anyone on the same network, without the room code.

**Proof (test).** Twelve silent connections were kept up for 25 seconds. A remembered friend with the right code got in
once and was refused 24 times. The host got no "failed attempt" event. After the attack, joining worked again.
Confidence: high.

**Impact.** New guests, and friends who lost their connection, cannot get in. People already inside are not affected.
`THREAT_MODEL.md` row 4 admits that a flood can do this, but not how little is needed or that it leaves no trace.

**Fix.** Allow two or three unproven connections per address, count connections that time out, shorten the time for the
first message, and tell the host. An attacker with many addresses can still disturb, so this reduces the problem only.

**Regression test.** Fill one address's share, then join from another address (`127.0.0.2` works on Windows).

---

## SA-07 (Low): A hostile host can skip the question

**What is wrong.** The question appears only if the host's *snapshot* (the room's values, sent on joining) differs from
your project. A hostile host can say that the room is empty and then send the values as normal live edits
(`crates/mixerlink-app/src/coordinator/live.rs`, `sync_message`).

**Proof (test).** The guest's volume went from 0.8 to 0.1 with no question. Confidence: high.

**Impact.** `USER_GUIDE.md:30` says "**Nothing is written before you answer.**" and `THREAT_MODEL.md` row 10 lists the
question as protection from a dishonest host. It is not one. Undo, locks, dry run and Pause still help.

**Fix.** Correct both texts. Optionally start new guests paused, or ask when many controls change shortly after joining.

**Regression test.** An empty snapshot followed by many edits triggers the chosen warning.

## SA-08 (Low): Blocking the waiting list, and asking again after Deny

**What is wrong.** At most four people can wait, and one person can fill all places with four made-up device keys
(`crates/mixerlink-net/src/host.rs`, `first_decision`). Deny is not remembered.

**Proof (test).** With four waiting, an honest fifth person got "room full". A denied device asked again 13 times in
3 seconds. Confidence: high.

**Impact.** Somebody who has the code can annoy the host and keep friends out. The only way out is a new room with a new
code.

**Fix.** Limit waiting places per address, wait longer after each Deny, and offer "Deny and block" and "New code".

**Regression test.** Deny a device and check that an immediate second request is refused without a new card.

## SA-09 (Low): Unlimited file offers from a hostile host

**What is wrong.** The limit of 50 offers counts per owner (`crates/mixerlink-app/src/coordinator/files.rs:109`). The guest
does not check that the owner is in the room (`:349`), so a hostile host can invent a new owner each time.

**Proof (test).** 5,000 offers from 5,000 invented people were listed in under 4 seconds, with two people in the room.
Confidence: high. Running out of memory was not tried.

**Fix.** Ignore offers from people who are not in the room, and add an overall limit (for example 400).

**Regression test.** Offers from unknown owners are dropped, and the total stays under the limit.

## SA-10 (Low): Fingerprint 0 switches the plugin check off

**What is wrong.** Plugin edits carry a *guard*, a fingerprint that says which plugin is meant. The script skips the check
if it is 0 (`fl_bridge/MixerLink/ml_capabilities.py:522`), and Rust accepts 0 from other people.

**Proof.** Test with the fake FL Studio: a wrong guard was refused, guard 0 moved the knob. The real script has the same
rule (trace). Confidence: high.

**Impact.** A hostile person in the room can move knobs without knowing which plugin is there. Honest programs are not
affected.

**Fix.** Refuse guard 0 from the network for every control that belongs to a channel or plugin.

**Regression test.** Such an edit is refused by the network side and by the script.

## SA-11 (Low): A note keeps sounding after a role change

**What is wrong.** When a Co-op guest holds a live note and becomes Follow, the "note off" is dropped because Follow may
not send notes. `set_role` in `room.rs` does not stop the notes. The script has no longest time for a note
(`fl_bridge/MixerLink/ml_state.py:868`).

**Proof (test).** The note was still held 3 seconds after the role change and the "note off". It stopped when the guest
left. Live notes are off by default. Confidence: high.

**Fix.** Stop a person's notes when their role changes, and end every note after, say, 30 seconds.

**Regression test.** Note on, role to Follow: no note is held.

## SA-12 (Low): The device number is too short

**What is wrong.** The approval card says that names can be faked and suggests comparing the device number
(`crates/mixerlink-ui/src/screens/home.rs:558`). That number has only 8 characters (`crates/mixerlink-proto/src/ids.rs:18`),
about 4.3 billion possibilities. Also, `join_request` (`room.rs:759`) does not warn if the name is already in use.

**Proof.** Measured: the app's own key function made about 13,500 keys per second on one processor core. At that rate, a
key with a chosen number takes about 88 core-hours, or 11 hours on 8 cores. Special software would be faster. No matching
key was made. Confidence: high.

**Impact.** Somebody with the room code could copy a friend's name and visible number. "Remembered" devices are safe,
because the program compares the full number.

**Fix.** Show at least 20 characters in groups, and warn about names already in use.

**Regression test.** Check the length shown, and the warning for a second "Ari".

## SA-13 (Low): The Approve button can move

**What is wrong.** Waiting people are listed one below the other (`home.rs:509`). When a card disappears, the next one
moves up, so its Approve button can land under the mouse. The suggested role is Co-op, the strongest role for a guest.

**Proof (trace).** Not tried in a window. Confidence: medium.

**Impact.** A double click, or a card that vanishes at the wrong moment, can let in the wrong person.

**Fix.** Ignore clicks for about a second after the list changes, or keep an empty place where the card was.

**Regression test.** A UI test that double-clicks Approve with two people waiting. Only one may be approved.

## SA-14 (Low): Crowding out the security log

**What is wrong.** The log keeps 5,000 lines (`crates/mixerlink-store/src/db.rs:30`). Every finished download adds one
(`files.rs:712`), and guests may download as often as they like. Lines are also dropped when the queue of SA-01 is full.

**Proof (test).** A Follow guest finished about 5,400 downloads in half a second. Only about 1,700 of those lines were
saved, and the rest were lost. Older entries were still there in this short test. Pushing them out needs a longer flood
(trace). Confidence: high for lost lines, medium for pushing out old ones.

**Fix.** Limit downloads per person, combine equal lines, and keep important entries (ban, approve) separately.

**Regression test.** 10,000 downloads must not remove a "joined" or "banned" entry.

---

## SA-15 (Info): Others can start a recording on your PC

"Record" and "record arm" are synced controls (`crates/mixerlink-proto/src/daw.rs:13`, `:29`). A test switched Record on in
a guest's fake FL Studio. If a microphone is set up on an armed track, the real program could then record sound to the
owner's disk (not tried). MixerLink does not send that recording to anybody.
**Fix:** keep these two off by default, or mention it in the user guide. **Test:** with default settings, a remote Record
edit is not written.

## SA-16 (Info): ADR 0010 describes a protection that is missing

The project accepts a known problem in a maths library, RUSTSEC-2026-0620. The **first** reason holds: the library's source
shows that the faulty code is built only with experimental ("nightly") Rust. The **second lock** does not exist:
`.cargo/config.toml` does not select the `serial` backend. The project lead already knows this.
**Fix:** add `--cfg curve25519_dalek_backend="serial"`, and check that it also counts in `scripts/build_release.ps1:105`, which
passes extra compiler flags. An environment variable named `RUSTFLAGS` would replace flags from the file. **Test:** a check
that fails if the setting is missing.

## SA-17 (Info): Administrator scripts in a changeable folder

`SETUP_WINDOWS.md:104-107` tells the user to run the firewall script as administrator. Installed copies lie in the user's own
folder. A harmful program already running as that user could change the script and gain administrator rights. The threat
model says a PC with malware is out of scope, so this is a note (trace).
**Fix:** mention the risk, or show the short firewall command to paste instead. Signed scripts are the long-term answer.
**Test:** none that is useful.

## SA-18 (Info): The stronger download check is not explained

`SETUP_WINDOWS.md:23-27` compares a checksum (a fingerprint of the file) from the same page as the download. That finds damaged
files, but whoever can swap the download can swap the checksum too. The release also has an *attestation*, a signed
statement about where the file was built, and the guide does not mention it.
**Fix:** add `gh attestation verify <file> --repo <owner>/<repo>`, and buy a code-signing certificate later. **Test:** none.

## SA-19 (Info): Texts that promise too much

* `crates/mixerlink-ui/src/screens/live.rs:264` says a banned device "cannot ask to join your rooms again". The ban belongs
  to the device key, so a fresh installation counts as a new device. Say so, and advise a new room code.
* `crates/mixerlink-app/src/support.rs:3-4` says the support log never holds names of files. File names are kept on purpose
  when text is cleaned. No log call that writes a peer's file name was found, but the comment is too strong.
* Log files are limited in number (7) but not in size (`crates/mixerlink-app/src/logging.rs:50`).

**Test:** a support-log test with a file name in the log text, matching whatever the text finally promises.

---

## Checked and held up

"Read" means by following the code. "Tested here" means also tried in this audit.

* **Room code and encryption (read).** 60 random bits from Windows' random generator, one guess per connection, wrong
  guesses counted. The proof is tied to the encrypted connection, so somebody in the middle *without* the code fails. Only
  TLS 1.3, no session resumption, no early data.
* **Before approval (read).** Nothing but the join request reaches the app: no edits, files or plugin lists.
* **Bans in normal use (tested here).** Without the flood of SA-01, a ban survived a restart and was enforced.
* **Roles and senders (read).** The host refuses messages in somebody else's name. No one can be given the Host role.
* **Files (read).** Path tricks (`..`, device names, hidden streams, trailing dots, network paths, links) are refused.
  Nothing is overwritten, and the whole file is checked by its hash. Received files get the Windows "from the internet"
  mark, and an existing project test checks that.
* **Pause, dry run, locks (read).** Pause was also tested here: an edit was held back, except as described in SA-03.
* **Readers for untrusted data (read).** Sizes are checked before memory is used, for messages, MIDI, `.flp`, plugin files,
  JSON and settings. No way to crash them from outside was found by reading. No fuzzing (feeding random data) was done.
* **Large plugin lists (tested here).** Comparing eight lists of 5,000 plugins took 0.19 s.
* **FL Studio script (read).** It cannot open, save, delete or render projects, or use files or the network.
* **Install and uninstall scripts (read).** They refuse links, check hashes, and do not build commands from text.
* **GitHub workflows (read).** Actions are pinned to exact versions, rights are small, and pull-request titles are not used
  in commands.
* **Dependencies (tested here, offline).** `cargo deny` passed. `cargo audit` on the committed lock file found only
  RUSTSEC-2026-0620 (SA-16) and three *unmaintained* crates (`zvariant`, `zvariant_derive`, `zbus_names`). `cargo deny` is set
  to report unmaintained crates only when the project uses them directly. The advisory list was a local copy from the same
  day.

## Not covered

* **Code written after commit `989e868`**, above all sending live notes from a MIDI keyboard. It has its own tests, but no
  audit.
* **Two real PCs.** Wi-Fi, firewall behaviour and address takeover were not tried. The attacks used a simulated FL Studio. The
  real one was only tried with honest edits.
* **The windows of the app** were read, not clicked through.
* **Installers and scripts** were read, not run. The GitHub workflows were not run.
* **`crates/mixerlink-sim` and `fuzz/`**, and long tests of memory use or random data.
* **Read only briefly or not at all:** the matrix, theme and icon code of the UI, `bridge_test.rs` in the command line tool,
  `check_env.ps1`, `run_fuzz.ps1`, `run_sim_lan.ps1`, and the source code of most third-party crates.
* **Timing attacks** (learning secrets from how long an answer takes) were not measured.

## Needs an outside human expert

1. **A cryptography professional** for the joining handshake and the unaudited `spake2` crate, including SA-16.
2. **A penetration test** (hired testers try to break in) on a real network with a hostile guest and a hostile host.
3. **A Windows specialist** for the installer, the firewall rule and code signing.
4. **A second look after the fixes**, above all SA-01 to SA-03, because reconnecting and saving affect each other.
