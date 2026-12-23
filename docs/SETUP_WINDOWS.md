# Set up MixerLink on Windows

Everybody in the room does steps 1 to 5. Only the **host** (the person who opens the room) also does step 6.
You need 64-bit Windows 10 or 11 and FL Studio. Start FL Studio once before you begin, so its folders exist.

To see what is still missing at any time, run `check_env.ps1` (it changes nothing):

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\check_env.ps1
```

> **How to run a script.** Open the MixerLink folder in Explorer, right-click an empty spot and choose
> "Open in Terminal". Paste the command and press Enter. `-ExecutionPolicy Bypass` lets this one
> script run; it does not change your Windows settings.

## 1. Get MixerLink

There is no published release yet. Build it from source: see the [README](../README.md#start-from-source).

Once there are releases, download the zip only from the project's GitHub page and check it before unpacking:

```powershell
Get-FileHash .\MixerLink-<version>-windows-x64.zip -Algorithm SHA256
```

The result must equal the line in `SHA256SUMS.txt`. The programs are not signed yet, so Windows may say
"Windows protected your PC". Go on only if the checksum matched.

The checksum finds damaged downloads. It does not prove who made the file, because both come from the same page. For that,
each release also has an *attestation*: a signed statement that GitHub built this file from this project's code. With the
[GitHub command line tool](https://cli.github.com) you can check it:

```powershell
gh attestation verify .\MixerLink-<version>-windows-x64.zip --repo alyashraf184/MixerLink
```

## 2. Install loopMIDI

FL Studio talks to other programs through MIDI. loopMIDI creates a *virtual MIDI cable*: a MIDI
connection that exists only in software.

1. Download loopMIDI from its maker's own site: <https://www.tobias-erichsen.de/software/loopmidi.html>
2. Install and open it.

loopMIDI is not part of MixerLink. Its free licence is for private use. If you use it for work, read the licence on
that site first.

## 3. Create two ports

MixerLink uses two cables, one for each direction. The names must be **exactly** these, with the same capital letters:

| Port name | Direction |
|---|---|
| `MixerLink-ToFL` | MixerLink to FL Studio |
| `MixerLink-FromFL` | FL Studio to MixerLink |

In loopMIDI, type the name in the box at the bottom ("New port-name") and press **+**. Do this for both.

The ports exist only while loopMIDI is running. Right-click its icon next to the clock and switch on autostart
if you want it to start with Windows.

## 4. Install the FL Studio script

FL Studio needs a small script that reads and moves its controls. Choose one way:

* **In the app:** open the FL Studio page and press the install button.
* **With PowerShell:**

  ```powershell
  powershell -ExecutionPolicy Bypass -File .\scripts\install_fl_script.ps1
  ```

  Add `-WhatIf` at the end to see what it would do first. If FL Studio keeps its data somewhere else, add
  `-UserDataDir "D:\My FL data\FL Studio"`.

The script goes to `Documents\Image-Line\FL Studio\Settings\Hardware\MixerLink`. If other files with the same names
are there, they are backed up to `%LOCALAPPDATA%\MixerLink\backups\fl-script` first.

## 5. Switch it on in FL Studio

1. Start loopMIDI, then FL Studio.
2. Open **Options > MIDI settings**.
3. In the **Input** list, click `MixerLink-ToFL`.
   * Switch on **Enable**.
   * Set **Controller type** to `MixerLink`.
   * Set **Port** to a number nothing else uses, for example `77`. Drag the number up or down with the mouse. The mouse
     wheel changes it by one.
4. In the **Output** list, click `MixerLink-FromFL` and set the **same** port number, `77`.
   The equal number is how FL Studio knows that the two belong together.
   * **Check this even if FL Studio has filled in everything by itself.** It often finds the script alone, but gives the
     number to the output `MixerLink-ToFL`. That is the wrong cable: FL Studio's answers never reach MixerLink. Only
     `MixerLink-FromFL` may have the number of the input.
5. Start MixerLink. The FL Studio page should show **Connected**.

## 6. Host only: let others reach your PC

### Set your network to Private

Windows sorts networks into *Public* (cafes, airports) and *Private* (your home or studio). On a Public network your PC
should hide from the others, so MixerLink's firewall rule works only on Private ones.

1. Open **Windows Settings > Network & internet**.
2. Click your connection (Wi-Fi or Ethernet), then its properties.
3. Choose **Private network**.

Do this only at home or in a studio where you trust the people on the network. Never do it in a cafe or hotel.

### Add the firewall rule

The Windows Firewall blocks connections from outside. This script adds one narrow exception: only MixerLink, only one
UDP port (UDP is the kind of network traffic MixerLink uses), only Private networks, only your local network.

First look at what it would do:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\setup_firewall.ps1 -WhatIf
```

Then right-click PowerShell, choose **Run as administrator**, go to the MixerLink folder and run the same line without `-WhatIf`.

A script that runs as administrator may change anything on your PC, and this one lies in a folder that other programs of
yours can write to. So use the copy from a download you checked, and look into the file if you are unsure.

* You changed the port in the settings? Add `-Port 50000` (your number).
* You built from source? Add `-ExePath "C:\full\path\to\mixerlink-ui.exe"`.
* The rule belongs to this one exe. Run the script again after moving MixerLink.

If Windows itself asks "Allow access?" when MixerLink starts, tick only **Private networks** and press Allow. Do not press Cancel:
Windows then adds a rule that blocks MixerLink, and a blocking rule always wins (see
[Nobody can join my room](#nobody-can-join-my-room)).

### Rooms in the list (optional)

Rooms can announce themselves on the network, so guests see them in a list. A **guest's** firewall may block those
announcements. Typing the host's address or pasting the invite always works. If you want the list, run
`setup_firewall.ps1` with `-AllowDiscovery` on that PC. It also opens UDP port 5353, which is used for such announcements.

## Troubleshooting

### MixerLink says the MIDI ports are missing

loopMIDI is not running, or a name is different. Compare the names letter by letter. A port called just `MixerLink` belongs to the
old prototype and is not used any more.

### MixerLink says the ports are busy

Another program has them open. Close other MIDI programs and a second MixerLink. In FL Studio, enable `MixerLink-FromFL` only as an
output, never as an input.

### MixerLink waits for the script

* `MixerLink` is not in the Controller type list: run step 4 again, then restart FL Studio.
* The input is not enabled, or the port numbers of input and output differ: check step 5.
* The output `MixerLink-ToFL` has the input's number. It belongs to the output `MixerLink-FromFL`: see step 5.
* You have just updated the script: close FL Studio and start it again. The button **Update MIDI scripts** does not load
  it, because that button only looks for updates on the internet.
* Open **View > Script output** in FL Studio. If there is an error in red, copy it into a bug report.

### Nobody can join my room

1. Both PCs must be on the same network. Guest Wi-Fi often keeps devices apart.
2. The host's network must be Private, and the firewall rule must exist. Run `check_env.ps1`.
3. A block rule wins over ours. Open **Windows Defender Firewall with Advanced Security > Inbound Rules** and delete
   entries for `mixerlink-ui` that show a red "blocked" sign.
4. A VPN can hide the local network. Switch it off to test.
5. Several wrong codes lead to a waiting time of 30 seconds or more. Wait, then try again.

### The installer script refuses the folder

It wants the folder that contains `Settings\Hardware`. FL Studio shows its user data folder in **Options > File settings**.
Links to other folders are refused on purpose. Give the real folder with `-UserDataDir`.

## Remove everything

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\uninstall_all.ps1 -WhatIf
```

Without `-WhatIf` it removes the FL Studio script and the firewall rule (the rule needs administrator rights). Add
`-RemoveData` to delete settings, remembered devices and backups too; you must type `DELETE` to confirm. Files you received in
`Documents\MixerLink` always stay. Remove loopMIDI in Windows Settings > Apps.
