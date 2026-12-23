//! Hosting and joining. News are printed as they happen; typed commands replace buttons.
//!
//! `quit`, Ctrl+C or the end of the input says goodbye first.

use crate::screen::{ask, say};
use crate::{GuestRole, Outcome};
use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use mixerlink_app::api::{
    ActivityItem, ActivityKind, AppCommand, AppSnapshot, Backend, EditOutcome, Phase, TransferState,
};
use mixerlink_app::{Engine, EngineOptions, NoMidiPorts};
use mixerlink_proto::control::{Note, Role};
use mixerlink_proto::{DeviceId, OfferId, PeerId};
use std::io::BufRead;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

const CODE_VARIABLE: &str = "MIXERLINK_CODE";
/// Looks at the state at least this often, even if a wake-up got lost.
const LOOK_EVERY: Duration = Duration::from_millis(500);
const START_LIMIT: Duration = Duration::from_secs(5);

const HELP: &str = "Commands:
  approve <number> [co-op|follow|inspector]   let somebody in
  deny <number>                               turn somebody away
  people                                      who is here
  role <number> <co-op|follow|inspector>      change what somebody may do (host)
  kick <number> / ban <number>                remove somebody (host)
  apply / keep                                take over the room's values, or keep yours
  pause / resume                              live sync
  note <text>                                 send a message
  offers                                      list files
  offer <path>                                offer a project or a sound file
  accept <number> [folder] / decline <number>
  quit                                        leave the room";

enum Input {
    Changed,
    Line(String),
    /// Nothing more can be typed.
    End,
}

fn options(no_fl: bool) -> Result<EngineOptions> {
    let mut options = EngineOptions::from_env()?;
    if no_fl {
        options.ports = Arc::new(NoMidiPorts);
    }
    Ok(options)
}

pub fn host(name: String, port: Option<u16>, local_only: bool, no_fl: bool) -> Result<Outcome> {
    let mut options = options(no_fl)?;
    if local_only {
        let port = port.or(options.port).unwrap_or(0);
        options.bind = Some(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port));
        options.mdns = false;
    }
    let engine = Engine::start(options)?;
    let default_role = engine.snapshot().config.default_role;
    stay(
        &engine,
        AppCommand::CreateRoom {
            name,
            port,
            default_role,
        },
    )
}

pub fn join(invite: Option<String>, addr: Option<SocketAddr>, no_fl: bool) -> Result<Outcome> {
    let command = match (invite, addr) {
        (Some(invite), _) => AppCommand::JoinInvite(invite),
        (None, Some(addr)) => AppCommand::JoinAddress {
            addr,
            code: match std::env::var(CODE_VARIABLE) {
                Ok(code) => code,
                Err(_) => prompt("Room code: ")?,
            },
        },
        (None, None) => AppCommand::JoinInvite(prompt("Invite: ")?),
    };
    let engine = Engine::start(options(no_fl)?)?;
    stay(&engine, command)
}

fn prompt(question: &str) -> Result<String> {
    ask(question);
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let line = line.trim();
    if line.is_empty() {
        bail!("nothing was entered");
    }
    Ok(line.to_owned())
}

fn read_keyboard(to: &SyncSender<Input>) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if to.send(Input::Line(line)).is_err() {
            return;
        }
    }
    let _ = to.send(Input::End);
}

/// Ctrl+C leaves the room politely, like `quit`. Without this the others would only see a
/// lost connection.
fn watch_ctrl_c(to: SyncSender<Input>) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let Ok(runtime) = runtime else { return };
        if runtime.block_on(tokio::signal::ctrl_c()).is_ok() {
            let _ = to.send(Input::End);
        }
    });
}

/// Enters a room, and returns when it is over.
fn stay(engine: &Engine, enter: AppCommand) -> Result<Outcome> {
    let (inputs, queue) = sync_channel(64);
    let wake = inputs.clone();
    engine.on_change(Box::new(move || {
        // A full queue means that we are about to look anyway.
        let _ = wake.try_send(Input::Changed);
    }));
    watch_ctrl_c(inputs.clone());
    engine.send(enter);
    wait_for_start(engine)?;
    std::thread::spawn(move || read_keyboard(&inputs));

    let mut console = Console::default();
    let result = console.run(engine, &queue);
    if !engine.shutdown() {
        say("Closing took too long.");
    }
    result
}

/// The command is carried out in the background; `Idle` before that is not the end.
fn wait_for_start(engine: &Engine) -> Result<()> {
    let end = Instant::now() + START_LIMIT;
    loop {
        let s = engine.snapshot();
        if s.phase != Phase::Idle || !s.notices.is_empty() {
            return Ok(());
        }
        if Instant::now() > end {
            bail!("MixerLink did not start");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Remembers what was printed already.
#[derive(Default)]
struct Console {
    phase: Phase,
    last_notice: u64,
    last_item: Option<ActivityItem>,
    question: Option<usize>,
    /// People who knocked, with the number we gave them. A number is never reused, so a
    /// late `approve 1` cannot let in somebody else.
    waiting: Vec<(usize, DeviceId)>,
    /// The same for people in the room and for offers.
    people: Vec<PeerId>,
    offers: Vec<OfferId>,
    next_number: usize,
}

impl Console {
    fn run(&mut self, engine: &Engine, queue: &Receiver<Input>) -> Result<Outcome> {
        loop {
            let s = engine.snapshot();
            let was_in = self.phase.in_room();
            self.show(&s);
            if s.phase == Phase::Idle {
                if was_in {
                    return Ok(Outcome::Fine);
                }
                bail!("no room was entered");
            }
            match queue.recv_timeout(LOOK_EVERY) {
                Ok(Input::Changed) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Input::Line(line)) => {
                    let line = line.trim();
                    if line == "quit" {
                        return Ok(Outcome::Fine);
                    }
                    match self.understand(line, &engine.snapshot()) {
                        Ok(Some(command)) => engine.send(command),
                        Ok(None) => {}
                        Err(problem) => say(&format!("{problem:#}. Type `help`.")),
                    }
                }
                Ok(Input::End) | Err(RecvTimeoutError::Disconnected) => return Ok(Outcome::Fine),
            }
        }
    }

    fn show(&mut self, s: &AppSnapshot) {
        for notice in s.notices.iter().filter(|n| n.id > self.last_notice) {
            say(&format!("* {}", notice.text));
        }
        self.last_notice = s.notices.last().map_or(self.last_notice, |n| n.id);
        for peer in &s.peers {
            if !self.people.contains(&peer.id) {
                self.people.push(peer.id);
            }
        }
        for o in &s.offers {
            if !self.offers.contains(&o.offer.id) {
                self.offers.push(o.offer.id);
            }
        }
        if s.phase != self.phase {
            self.phase = s.phase;
            show_phase(s);
        }
        self.show_activity(s);
        self.show_waiting(s);
        if self.question != s.sync.pending_snapshot {
            self.question = s.sync.pending_snapshot;
            if let Some(count) = self.question {
                say(&format!(
                    "? {count} controls differ from the room. Type `apply` to take over the room's values, or `keep`."
                ));
            }
        }
    }

    fn show_activity(&mut self, s: &AppSnapshot) {
        let printed = self.last_item.as_ref();
        let start = printed
            .and_then(|last| s.activity.iter().rposition(|item| item == last))
            .map_or(0, |at| at + 1);
        for item in s.activity.iter().skip(start) {
            say(&describe(item, s));
        }
        if let Some(last) = s.activity.last() {
            self.last_item = Some(last.clone());
        }
    }

    fn show_waiting(&mut self, s: &AppSnapshot) {
        self.waiting
            .retain(|(_, device)| s.pending.iter().any(|p| p.device == *device));
        for guest in &s.pending {
            if self.waiting.iter().any(|(_, d)| *d == guest.device) {
                continue;
            }
            self.next_number += 1;
            let number = self.next_number;
            self.waiting.push((number, guest.device));
            let known = if guest.trusted { ", known device" } else { "" };
            say(&format!(
                "? {} wants to join (from {}, device number {}{known}). Type `approve {number}` or `deny {number}`.",
                guest.name,
                guest.addr.ip(),
                guest.device.code()
            ));
            if guest.name_in_use {
                say(
                    "  Careful: somebody else already has this name. Ask them to read out their device number.",
                );
            }
        }
    }

    /// Turns a typed line into a command. `None`: it was answered right here.
    fn understand(&self, line: &str, s: &AppSnapshot) -> Result<Option<AppCommand>> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        let (first, second) = rest.split_once(' ').unwrap_or((rest, ""));
        let second = second.trim();
        let number = || first.parse::<usize>().context("a number is missing");
        let role = |text: &str| -> Result<Role> {
            GuestRole::from_str(text, true)
                .map(Role::from)
                .map_err(|_| anyhow::anyhow!("the role must be co-op, follow or inspector"))
        };
        let waiting = || -> Result<DeviceId> {
            let number = number()?;
            let found = self.waiting.iter().find(|(n, _)| *n == number);
            found
                .map(|(_, device)| *device)
                .context("nobody with this number is waiting")
        };
        let person = || -> Result<PeerId> {
            let id = number()?.checked_sub(1).and_then(|n| self.people.get(n));
            id.copied()
                .filter(|id| s.peers.iter().any(|p| p.id == *id))
                .context("nobody with this number is here")
        };
        let offer = || {
            let id = number()?.checked_sub(1).and_then(|n| self.offers.get(n));
            id.copied().context("no such offer")
        };
        Ok(Some(match word {
            "" => return Ok(None),
            "help" => {
                say(HELP);
                return Ok(None);
            }
            "people" => {
                self.list_people(s);
                return Ok(None);
            }
            "offers" => {
                self.list_offers(s);
                return Ok(None);
            }
            "approve" => AppCommand::Approve {
                device: waiting()?,
                role: if second.is_empty() {
                    s.config.default_role
                } else {
                    role(second)?
                },
                remember: false,
            },
            "deny" => AppCommand::Deny { device: waiting()? },
            "role" => AppCommand::SetRole {
                peer: person()?,
                role: role(second)?,
            },
            "kick" => AppCommand::Kick(person()?),
            "ban" => AppCommand::Ban(person()?),
            "apply" => AppCommand::ResolveSnapshot { apply: true },
            "keep" => AppCommand::ResolveSnapshot { apply: false },
            "pause" => AppCommand::SetPaused(true),
            "resume" => AppCommand::SetPaused(false),
            "note" => AppCommand::SendNote(Note::clean(rest)),
            "offer" => offer_file(rest)?,
            "accept" => AppCommand::AcceptOffer {
                offer: offer()?,
                folder: (!second.is_empty()).then(|| PathBuf::from(second)),
            },
            "decline" => AppCommand::DeclineOffer(offer()?),
            _ => bail!("unknown command"),
        }))
    }

    fn list_people(&self, s: &AppSnapshot) {
        for (number, id) in (1..).zip(&self.people) {
            let Some(p) = s.peers.iter().find(|p| p.id == *id) else {
                continue;
            };
            let me = if p.is_me { " (you)" } else { "" };
            let paused = if p.status.paused { ", paused" } else { "" };
            say(&format!(
                "  {number}. {}{me}, {}{paused}",
                p.name,
                p.role.label()
            ));
        }
    }

    fn list_offers(&self, s: &AppSnapshot) {
        if s.offers.is_empty() {
            say("  No files.");
        }
        for (number, id) in (1..).zip(&self.offers) {
            let Some(o) = s.offers.iter().find(|o| o.offer.id == *id) else {
                continue;
            };
            let state = match &o.state {
                TransferState::Offered if o.mine => "offered by you".to_owned(),
                TransferState::Offered => "waiting for your answer".to_owned(),
                TransferState::Declined => "declined".to_owned(),
                TransferState::Active { done, total } => format!("{done} of {total} bytes"),
                TransferState::Finished { path } => format!("saved as {}", path.display()),
                TransferState::Failed(why) => format!("failed: {why}"),
                TransferState::Withdrawn => "withdrawn".to_owned(),
            };
            say(&format!(
                "  {number}. {} ({} bytes): {state}",
                o.offer.path.file_name(),
                o.offer.size
            ));
        }
    }
}

fn offer_file(path: &str) -> Result<AppCommand> {
    if path.is_empty() {
        bail!("a path is missing");
    }
    // Paths copied from the Explorer are in quotes.
    let path = std::path::absolute(path.trim_matches('"')).context("that is not a path")?;
    let is_project = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("flp"));
    Ok(if is_project {
        AppCommand::OfferCheckpoint {
            path,
            note: String::new(),
        }
    } else {
        AppCommand::OfferSamples(vec![path])
    })
}

fn show_phase(s: &AppSnapshot) {
    match s.phase {
        Phase::Idle | Phase::Opening => {}
        Phase::Hosting => {
            let Some(room) = &s.room else { return };
            say(&format!("Room \"{}\" is open.", room.name));
            if let Some(code) = &room.code {
                say(&format!("Code:    {}", code.reveal()));
            }
            if let Some(invite) = &room.invite {
                say(&format!("Invite:  {invite}"));
            }
            for addr in &room.addrs {
                say(&format!("Address: {addr}"));
            }
            say("Type `help` for the commands and `quit` to close the room.");
        }
        Phase::Connecting => say("Connecting ..."),
        Phase::WaitingForApproval => {
            say("The code is right. Waiting for the host to let you in.");
            if let Some(device) = &s.my_device {
                say(&format!(
                    "Your device number, in case the host asks: {}",
                    device.code()
                ));
            }
        }
        Phase::Joined => {
            let name = s.room.as_ref().map_or("", |r| r.name.as_str());
            let role = s.my_role.map_or("", Role::label);
            say(&format!("You are in \"{name}\" as {role}."));
        }
        Phase::Reconnecting => say("Connection lost. Trying again ..."),
    }
}

fn describe(item: &ActivityItem, s: &AppSnapshot) -> String {
    let who = item
        .peer
        .and_then(|id| s.peers.iter().find(|p| p.id == id))
        .map_or("Somebody", |p| p.name.as_str());
    match &item.kind {
        ActivityKind::Edit {
            key,
            old,
            new,
            outcome,
        } => {
            let from = old
                .as_ref()
                .map(|old| format!("{old} -> "))
                .unwrap_or_default();
            let result = match outcome {
                EditOutcome::Applied => "",
                EditOutcome::Locked => " (locked here)",
                EditOutcome::DryRun => " (only shown)",
                EditOutcome::Refused => " (refused by FL Studio)",
            };
            format!("  {who}: {} {from}{new}{result}", key.label())
        }
        ActivityKind::Note(text) => format!("  {who} says: {text}"),
        ActivityKind::Info(text) => format!("  {text}"),
        ActivityKind::Warning(text) => format!("! {text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_lines_become_commands() {
        let device = DeviceId([1; 32]);
        let console = Console {
            waiting: vec![(4, device)],
            ..Console::default()
        };
        let s = AppSnapshot::default();
        let read = |line: &str| console.understand(line, &s);
        assert!(matches!(
            read("approve 4 follow"),
            Ok(Some(AppCommand::Approve { device: d, role: Role::Follow, remember: false }))
                if d == device
        ));
        assert!(matches!(read("deny 4"), Ok(Some(AppCommand::Deny { .. }))));
        for wrong in [
            "approve",
            "approve 1",
            "approve 4 host",
            "kick 1",
            "accept 0",
            "offer",
            "dance",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        assert!(matches!(read(""), Ok(None)));
        assert!(matches!(
            read("offer \"C:\\a b\\x.FLP\""),
            Ok(Some(AppCommand::OfferCheckpoint { .. }))
        ));
    }
}
