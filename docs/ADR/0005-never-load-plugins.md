# 5. The scanner never loads plugins

**Decision.** Versions are read from file contents (`VERSIONINFO`, `moduleinfo.json`). No
plugin DLL is ever loaded, and there is no opt-in "probe" mode in version 1.
**Why.** Loading a DLL runs its code: it can crash, show licence windows, or be malware.
The brief suggested an optional probe in a separate process. It would still run unknown
code with the user's full rights, for little extra information, so it was left out.
**Cost.** Some plugins show "version unknown".
