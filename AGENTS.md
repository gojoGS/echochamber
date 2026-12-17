# echochamber

EchoChamber is a native client of the OpenCode harness.

## Project details

```
./opencode-sdk/             # client for the OpenCode server API
./echo-sdk/                 # wrapper and utility functions for working with Opencode server API
./echochamber-desktop/      # OpenCode GUI client 
```

We build against [the official Opencode server API](https://opencode.ai/docs/build/api) 


## opencode-sdk

A 1:1 port of the OpenCode server API. Types and methods should mirror the API spec.

## echo-sdk

Convenience code, higher level concepts, that the `opencode-sdk` won't or can't express. Toolkit for building the gui client.

## Headless testing

- **In-process UI tests:** `cargo test -p echochamber-desktop`. `echochamber-desktop/src/headless_tests.rs` drives the real `view`/`poll`/key-capture/popup wiring through Rune's windowless `Runtime` with synthetic clicks, right-clicks, and keys. No display or OpenCode server is needed.
  - Leave `AppSpec::setup: None` in tests: `setup` still runs under `headless_runtime` and starts HTTP workers. Inject worker results with `deliver()` so `poll` consumes them.
  - Use `TestConfig` to redirect `config_home()` to a temp dir and keep the real `~/.config/echochamber` untouched.
- **Debug binary tooling (screenshots/investigation):**
  ```sh
  env -u WAYLAND_DISPLAY -u DISPLAY -u WAYLAND_SOCKET target/debug/echochamber-desktop --snap /tmp/opencode/out.png --size 1000x700 --at 1
  env -u WAYLAND_DISPLAY -u DISPLAY -u WAYLAND_SOCKET target/debug/echochamber-desktop --script /tmp/opencode/script.json --frames 60 --every 30 --out /tmp/opencode/frames
  ```
  Debug builds include Rune's headless CLI (`--help`, `--snap`, `--tree`, `--script`, `--frames`/`--out`). Scripts are JSON arrays: `[{"t":0.1,"type":"tap","key":"settings-nav"}]`. The binary still loads the OpenCode password and starts workers, so live data requires the server.
