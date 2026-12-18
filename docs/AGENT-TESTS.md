# Agent tests

`rustudio test` plays a place in several separate sessions at once, one per
test, without a window, and writes a video of each. It's made for AI agents
(and people) who write a test as a Luau script, run it, then read the result
and watch the video. Each session is its own server and client with its own
copy of the place, so tests never see each other.

```sh
rustudio test place.rbxl tests/ --out results
```

```
running 3 test(s), 3 at once, into results
FAIL    fails                        4.4 s  this test fails on purpose
PASS    starts                       6.7 s
PASS    walk                         9.1 s
2/3 passed in 9.1 s — results/summary.json
```

Each test gets `results/<test>/`:

| File | What |
|---|---|
| `video.mp4` | the client's view, H.264, from Play's start, at game speed |
| `result.json` | how the run ended, the EndTest value, error and warning counts, frame times, the whole Output (the `--result` format) |
| `output.log` | the Output, one line each |
| `test.luau` | the test as it ran |

`results/summary.json` lists every test with its status (`pass`, `fail`,
`timeout`, `error`), why, and the paths above. The exit code is 0 when every
test passed.

## Writing a test

A test is one Luau file. It runs on the server and on the client at Play's
start (on the client once `Players.LocalPlayer` exists);
`RunService:IsServer()` tells the two apart. The client plays: it presses
keys and clicks through `VirtualInputManager`. The server checks, and ends
the test with `StudioTestService:EndTest(value)` (only the server can):
`true` or `{ok = true, reason = "…"}` passes, anything else fails, with
`reason` shown in the summary. A test that never calls EndTest times out at
`--seconds` (60 by default) of game time, and the summary shows the first
error from the test's own code (`harness:LINE`) when there was one.

The two sides talk through a RemoteEvent the server makes, as game scripts
do. [examples/agent-tests/walk.luau](../examples/agent-tests/walk.luau)
holds W for two seconds and checks the character moved.

### Input

`VirtualInputManager` is Roblox's own input service. Roblox keeps it to its
own scripts; rustudio opens these members in test runs only
(`RUSTUDIO_VIRTUAL_INPUT=1`, which `rustudio test` sets):

| Call | Gives the game |
|---|---|
| `SendKeyEvent(isPressed, keyCode, isRepeat, game)` | a key down or up (`Enum.KeyCode.W`, `Space`, `Return`, `LeftShift`, `One`…) |
| `SendMouseButtonEvent(x, y, button, isDown, game, 1)` | the left (0) or right (1) button down or up at x, y |
| `SendMouseMoveEvent(x, y, game)` | the pointer at x, y |
| `SendMouseWheelEvent(x, y, isForward, game)` | one wheel notch at x, y |
| `SendTextInputCharacterEvent(text, game)` | text typed into the focused TextBox |

Positions are pixels of the game view from its top-left: a button's centre
is `button.AbsolutePosition + button.AbsoluteSize / 2 + GuiService:GetGuiInset()`.
The input reaches the game on the next frame, through the same path as a
player's, so wait a frame (`task.wait()`) before checking what it did, and
between a button's down and up.

## Speed

Every frame moves the game exactly 1/60 s (`--fixed-dt 1/60`) and frames
run as fast as the machine draws them, so a test takes less time than it
plays when the place is light, and the video still plays at game speed.
Measured on an Apple M5 Pro (18 cores), 1280×720, a 17,000-part place: 30 s
of play in 21 s from launch to exit with the video, 8 such tests at once in
33 s; a small place's test in 2.4 s.

## Options

| Option | Default |
|---|---|
| `--out DIR` | `rustudio-tests/<date-time>` |
| `--jobs N` | half the CPU cores, at most 8 |
| `--seconds S` | 60: the timeout, in game time |
| `--window WxH` | 1280x720: the view and video size |
| `--fps N` | 30 video frames per second |
| `--no-video` | (faster) |
| `--online` | tests may reach the network |
| `--prepare` | first play the place once online, to fill the asset cache |
| `-- ARGS…` | given to each run as is (`--clients 2`, `--rtt 100`, `--device iphone_14`…) |

## Offline, and private assets

Tests run offline (`RUSTUDIO_OFFLINE=1`): only assets already in the cache
load, scripts' HTTP requests fail, and nothing reaches Roblox, so a test
can't touch live data (DataStores are local while signed out). Play the
place once online first (`--prepare`) to fill the cache. Assets private to
a group or a user don't download while signed out: those meshes, textures,
sounds and animations are missing from the videos.

## Underneath

Each test is a `rustudio` run:

```sh
rustudio place.rbxl --headless --no-plugins --play-only --fixed-dt 1/60 \
  --from-play --seconds 60 --window 1280x720 \
  --record out/video.mp4 --result out/result.json --log out/output.log \
  --luau server test.luau@0 --luau client test.luau@0
```

`--record FILE.mp4` (`--headless` only) reads each frame back and pipes it
to ffmpeg (`RUSTUDIO_FFMPEG`, else `ffmpeg` on the PATH; `h264_videotoolbox`
on macOS, `libx264` elsewhere, `RUSTUDIO_RECORD_CODEC` to change it),
`--record-fps` times per second of game time (crates/rustudio-player/src/record.rs).
It needs ffmpeg installed (`brew install ffmpeg`, `apt install ffmpeg`).

## Limits

rustudio isn't Roblox: physics, rendering and some engine API differ
([ENGINE-GAPS.md](ENGINE-GAPS.md); a stub prints a warning when called). A
test that passes here should be checked in Roblox Studio before it is
relied on.
