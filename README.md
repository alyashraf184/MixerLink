<img src="assets/logo.svg" alt="MixerLink logo: two linked mixer knobs" width="112" height="112">

# MixerLink

MixerLink lets FL Studio users on the same local network work together. It is a Windows program that runs next to FL Studio.
Join a room, and faders, knobs and steps that one person changes also change for the others. You can also compare
plugins and send each other project files.

It is an independent project. **It is not affiliated with or endorsed by Image-Line**, the maker of FL Studio.

## Status

**Version 0.1.0, in development. There is no release yet.** This is a rewrite in Rust of an older Electron prototype.

* This README describes what version 0.1.0 is designed to do. It does not say that every part is finished.
* Automated tests use a simulated FL Studio. Most live actions were also tried by hand in one real version, 24.1.2. The
  [capability matrix](docs/CAPABILITY_MATRIX.md) says which. Two PCs with two real FL Studios have not been tried yet.
* No outside security expert has reviewed it. Use it only with people you trust, on your own network, and work on a copy of your project.

## What it does

| | |
|---|---|
| **Live session** | Mixer, Channel Rack, steps, tempo, transport and plugin knobs follow each other. The last move wins. |
| **Setup match** | Shows which FL Studio versions and plugins are missing or different. It never starts a plugin. |
| **Files** | Offer a project or samples. Others get them only after they accept. Nothing is overwritten or opened by itself. |
| **Safety** | Roles, approval by the host, pause, dry run, locks and undo. |

It does **not** send audio, edit the piano roll live, or work over the internet. FL Studio does not let scripts change notes or playlist
clips, so those travel as project files. The [user guide](docs/USER_GUIDE.md#what-works-live-and-what-does-not) has the full list.

## Screenshots

![Welcome page with the logo and the button "Let's make music"](docs/screenshots/welcome.png)

MixerLink opens maximized with this page. One click, or Enter, leads to Home. The people, plugins and files in the pictures
below are made up (demo mode).

| | |
|---|---|
| **Home, before a session**<br/>![Home page with forms to create and join a room, found rooms, and the state of the setup](docs/screenshots/lobby.png) | **Home, with your room open**<br/>![Home page with the room code, a person who waits for approval, people, and the latest activity](docs/screenshots/home.png) |
| **Live session**<br/>![Live session page with people, activity and locks](docs/screenshots/live.png) | **Setup match**<br/>![Setup match page with a table that compares plugins](docs/screenshots/setup-match.png) |
| **Files**<br/>![Files page with offered projects and samples](docs/screenshots/files.png) | **FL Studio link**<br/>![FL Studio link page with the setup steps](docs/screenshots/fl-studio.png) |
| **Home, as a guest**<br/>![Home page of a guest with first steps, activity and people](docs/screenshots/home-joined.png) | **Settings**<br/>![Settings page](docs/screenshots/settings.png) |

The orange and slate grey fit next to FL Studio on the same screen. The logo shows two linked mixer knobs, and in the program they turn when
edits come in and go out. The settings offer a high contrast look and larger text. Animations stay off when they are switched
off in Windows.

## How it works

```mermaid
flowchart LR
  subgraph A["Computer A, host"]
    FA["FL Studio<br/>+ small script"] <-- "virtual MIDI cable" --> MA["MixerLink"]
  end
  subgraph B["Computer B"]
    MB["MixerLink"] <-- "virtual MIDI cable" --> FB["FL Studio<br/>+ small script"]
  end
  subgraph C["Computer C"]
    MC["MixerLink"] <-- "virtual MIDI cable" --> FC["FL Studio<br/>+ small script"]
  end
  MA <== "encrypted local network" ==> MB
  MA <== "encrypted local network" ==> MC
```

A small Python script inside FL Studio notices when you move a control. It tells MixerLink through a virtual MIDI cable (a MIDI
connection that exists only in software). MixerLink sends the change to the host, and the host passes it on. More in
[ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Start from source

You need 64-bit Windows 10 or 11, [Git](https://git-scm.com), [Rust](https://rustup.rs) and the Microsoft C++ build tools.

```powershell
git clone https://github.com/alyashraf184/MixerLink.git
cd MixerLink
powershell -ExecutionPolicy Bypass -File .\scripts\bootstrap.ps1   # says what is missing, installs nothing
cargo run --release -p mixerlink-ui
```

The first build downloads and compiles the libraries, so it takes a while.

### Try the demo

The demo needs no FL Studio, no loopMIDI and no second computer:

```powershell
cargo run --release -p mixerlink-ui -- --demo
```

### Use it with FL Studio

Follow [SETUP_WINDOWS.md](docs/SETUP_WINDOWS.md) (loopMIDI, the script, FL Studio's MIDI settings, the firewall), then the
[user guide](docs/USER_GUIDE.md).

## Security in short

* Traffic is always encrypted (TLS 1.3). A room needs a random code **and** the host's approval.
* Data from others is checked for size, type and range before use. Received files can only land in one folder.
* **You must trust the host.** All traffic passes through the host's computer.
* **Project files contain folder names**, often with your Windows user name. MixerLink does not remove them.
* **Received projects are untrusted.** FL Studio and your plugins read what is inside.
* The programs are not signed, and the library behind the room code (`spake2`) has not been audited.

Details: [threat model](docs/THREAT_MODEL.md), [input checks](docs/INPUT_VALIDATION.md). Found a hole? See [SECURITY.md](SECURITY.md).

## Limitations

* Windows only, at most 8 people, one local network.
* Needs [loopMIDI](https://www.tobias-erichsen.de/software/loopmidi.html), a separate program. Its free licence is for private use; check its terms.
* Everybody needs the same project open, and their own FL Studio and plugins.
* What can be synchronised depends on your FL Studio version.
* If the host leaves, the room ends.

## Repo map

| Path | What is inside |
|---|---|
| `crates/mixerlink-proto` | Message types and all size limits |
| `crates/mixerlink-crypto` | Device key, certificates, room code proof |
| `crates/mixerlink-net` | Rooms, joining, discovery, rate limits |
| `crates/mixerlink-sync` | Decides which edit wins, prevents echoes |
| `crates/mixerlink-fl-bridge` | Talks to the FL Studio script over MIDI |
| `crates/mixerlink-scanner` | Finds plugins and compares setups |
| `crates/mixerlink-assets` | Safe file transfer |
| `crates/mixerlink-store` | Settings, database, backups |
| `crates/mixerlink-app` | The engine that connects all parts |
| `crates/mixerlink-ui`, `mixerlink-cli` | The window and the command line |
| `crates/mixerlink-sim` | Simulated peers, bad networks, fuzzing |
| `fl_bridge/` | The Python script that runs inside FL Studio, and its tests |
| `scripts/` | Setup, checks and release scripts for PowerShell |
| `docs/` | Guides, protocol, threat model, decisions (`docs/ADR`) |

## Development checks

```powershell
.\scripts\run_checks.ps1                 # everything: format, lint, tests, licences, known holes
.\scripts\run_checks.ps1 -Only fmt,clippy
.\scripts\run_sim_lan.ps1 -Peers 4 -Chaos  # a pretend room with a bad network
.\scripts\run_fuzz.ps1 -Seconds 300      # floods the decoders with broken input
.\scripts\build_release.ps1              # zip and checksums in dist\
```

If Windows refuses to run scripts, put `powershell -ExecutionPolicy Bypass -File` in front. Every script explains itself:
`Get-Help .\scripts\run_checks.ps1 -Full`. GitHub runs the same checks on every push and pull request.

## Licence

**No licence has been chosen yet.** Until there is one, normal copyright applies: you may read the code here, but you have no
general permission to copy, change or redistribute it. The libraries MixerLink uses keep their own licences.
