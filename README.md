# t3-thread-keeper

**Keep your [T3 Code](https://github.com/pingdotgg/t3code) Claude threads reachable from the Claude app, even after T3 lets go of them.**

T3 Code runs Claude Code without Remote Control, and it shuts an idle thread's Claude down after a while. This small program sits between the two. It turns Remote Control on for every Claude thread, and it keeps that Claude running when T3 closes it. You can then pick the thread up from claude.ai/code, the Claude mobile app or another Claude session.

> **Unofficial.** This project is not affiliated with, endorsed by or supported by T3 Code or Anthropic. If something breaks while you use it, clear T3's Binary path setting and try again before you report a bug to them. Problems with this program belong in [this repository's issues](https://github.com/HoyeongJeon/t3-thread-keeper/issues).

## Read this before you install

- **It gives your claude.ai account control over this computer.** A kept Claude runs with the permissions T3 gave it, which is often "no permission checks". Anyone who gets into your claude.ai account can make it run commands here.
- **It applies to every Claude thread** you open in T3 while it is installed. It does not ask per thread.
- **Transcripts are stored on Anthropic's servers** while Remote Control is connected. See the [Remote Control docs](https://code.claude.com/docs/en/remote-control).
- **It relies on internals.** Remote Control for SDK sessions is not a documented feature, so an update of Claude Code or T3 Code can break this.
- **Kept sessions use memory:** roughly 200 MB each, a large one up to 1 GB. Nothing ends on a timer. Delete or archive threads you no longer need.

## What you need

- T3 Code, and Claude Code signed in with your own claude.ai account. Remote Control needs a paid plan and does not work with API keys. On Team and Enterprise an owner has to allow it first.
- 64-bit Windows, 64-bit Intel/AMD Linux (WSL included), or macOS.

The program runs your own, unmodified `claude`. It does not read or store your login. If Claude Code refuses to turn Remote Control on, the thread simply runs without it.

| System | State |
|---|---|
| Windows 11 | In real use since December 2026 (T3 Code 0.1.15, Claude Code 2.1.351) |
| WSL 2 (systemd) | Same |
| macOS | Works from v0.2.2 on, confirmed in real use (Claude Code 2.1.351) |
| Linux without WSL | Automated tests pass; not tried in real use. Without systemd, use v0.2.2 or later |

## Install or update

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/HoyeongJeon/t3-thread-keeper/main/install.ps1 -OutFile $env:TEMP\t3rc-install.ps1
powershell -ExecutionPolicy Bypass -File $env:TEMP\t3rc-install.ps1
```

**macOS, Linux, WSL**

```sh
curl -fsSL https://raw.githubusercontent.com/HoyeongJeon/t3-thread-keeper/main/install.sh | sh
```

The script prints a path. Put it in T3 on that machine: Settings → Providers → Claude → **Binary path**. Every machine (every T3 environment) has its own setting, so WSL needs its own install.

Then send a message in a Claude thread. It should appear in the Claude app's Code list as `T3 · <folder>` (Windows), `T3 WSL · <folder>`, `T3 Linux · <folder>` or `T3 Mac · <folder>`.

Updating while threads are running is safe. The binaries are not code-signed, so Windows may warn about them. You can also build your own with `cargo build --release --bin t3-thread-keeper`.

## What happens to a thread

- **While T3 has it open**, everything passes through unchanged.
- **When T3 lets go** (idle, or T3 quits), Claude keeps running with Remote Control on. Questions it would put to T3 get an answer at once: permission requests are denied, never granted.
- **When you reopen it in T3**, the running turn finishes first. Background agents and shells get up to 5 minutes. Then T3 resumes the conversation, and it keeps the same claude.ai address.
- **When you delete or archive it in T3**, the kept Claude ends within about a minute.
- **When the computer restarts**, kept sessions end. Opening the thread in T3 brings it back.

On WSL, Windows may shut the whole WSL machine down once nothing uses it, and the kept sessions go with it.

## Commands

```
t3-thread-keeper --t3rc-list                            show the kept sessions
t3-thread-keeper --t3rc-stop <session id|all> [--now]   end them (--now: do not wait for a running turn)
```

## Turn it off

- **Completely:** clear the Binary path in T3, then run `--t3rc-stop all`.
- **Remote Control off, program stays in place:** create an empty file named `disabled` next to the binary.
- **Remote Control on, but do not keep sessions:** create an empty file named `keep-disabled` next to the binary, then run `--t3rc-stop all`.
- **Back to the previous version:** the old binary is next to the new one, with `.old` at the end of its name.

## If a thread does not show up

Look at `logs/t3-thread-keeper.log` next to the binary. It records the Claude that was started (`real=`), Claude Code's answer to the Remote Control request, and why a session ended. The log and the `keep/` folder contain folder names, session addresses and tokens. Remove those before you post them anywhere.

The program looks for the real Claude in this order: the `T3RC_REAL_CLAUDE` variable, the first line of `real-claude.txt` next to the binary, `claude` on PATH, the newest nvm install (Linux and macOS), `~/.local/bin/claude`.

## How it works

T3 starts Claude Code in stream-json mode, where the `remoteControlAtStartup` setting has no effect. Claude Code does accept a `remote_control` control request there, but T3 never sends it. This program starts the real Claude, waits for T3's `initialize` to be answered, sends that one request and hides the reply from T3.

- **Keeper.** Each thread's Claude belongs to a small background process (the same binary, `--t3rc-keeper`) that runs outside T3's process tree. T3 talks to it over a connection on 127.0.0.1 that is protected by a token. T3 also cleans up after each Claude, and the keeper stays out of that on purpose. With systemd it moves to its own scope, because T3 stops the whole scope it started Claude in. On macOS, and on Linux without systemd, it starts outside T3's process tree and without the `T3CODE_CLAUDE_CLI` variable, because T3 kills everything that carries it.
- **One Claude per session.** A reopened thread always ends the kept Claude before a new one starts. A keeper that says nothing for 30 seconds is ended by force.
- **No orphans.** If the keeper dies, its Claude and the commands it is running go too. A program that Claude started as a separate daemon can stay behind. Windows uses a job object, Linux and macOS a small watchdog process.
- **Deleted threads** are noticed by reading T3's local database. It is opened read-only and never written.
- **Probes are left alone.** T3 also runs the binary for version and capability checks. Those go straight through.

## Development

`cargo test` runs the unit tests, and end-to-end tests against a stand-in for Claude (`src/bin/fake_claude.rs`). No account is needed. Pushing a tag `v*` tests on all three systems and publishes the binaries.

After a dependency change, refresh `THIRD-PARTY-LICENSES.txt` with `python scripts/third_party_licenses.py`.

## License

[MIT](LICENSE). The binaries contain other open-source code, listed in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

T3 Code, Claude and Claude Code are names of their respective owners and are used here only to say what this program works with.
