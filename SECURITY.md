# Security

## Report a problem privately

Please **do not** open a public issue for a security problem. Others could use it before there is a fix.

1. Go to the [Security page](https://github.com/alyashraf184/MixerLink/security) of this repository.
2. Press **Report a vulnerability**. Only the maintainer can read what you write there.
3. Tell us what you did, what happened, what you expected, and your MixerLink version.

If the button is missing, open a normal issue that says only "please contact me about a security problem", without details.

Do not send real room codes, your `device.key` file or private projects. Test only on computers and rooms that are yours.

MixerLink is a student project. There is no reward programme and no guaranteed answer time. We will tell you
honestly whether we can fix the problem, and we will name you in the release notes if you like.

## Supported versions

| Version | Security fixes |
|---|---|
| Latest 0.1.x | yes |
| The old Electron prototype | no |

## What counts

Examples of problems we want to know about:

* joining a room without the code or without the host's approval
* reading or changing traffic from outside the room
* writing a file outside the chosen folder, or overwriting one
* doing more than your role allows
* crashing or freezing MixerLink or FL Studio with a message
* a room code, user name or full folder path in a log or in shared data

Known limits are listed in the [threat model](docs/THREAT_MODEL.md). The most important ones: you must trust the host, an `.flp` file contains
folder names, received projects are untrusted input for FL Studio, the `spake2` library has not been audited, and
the programs are not signed.
