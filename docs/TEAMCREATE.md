# Team Create

Rustudio includes a Team Create client (`crates/rustudio-net`) for opening and collaborating on live Roblox cloud places with a signed-in Roblox account.

## Overview

- **Transport & session (`crates/rustudio-net/src/live.rs`, `handshake.rs`, `sessioncrypto.rs`)**: connects to the Team Create session endpoint returned by Roblox's join flow, negotiates the encrypted session transport, and maintains keepalive heartbeats (including background keepalive on mobile).
- **Replication (`crates/rustudio-net/src/replicator.rs`, `writer.rs`, `model.rs`)**: decodes initial join data, streaming chunks, instance creation/deletion, property and attribute updates, and terrain edits into the open document, and serializes local edits back to the session.
- **Collaborator presence (`src/collaborate_ui.rs`)**: tracks active collaborators, selection highlights, and collaborator cameras in the viewport and Explorer.
- **Drafts & script collaboration**: supports collaborative script editing and local draft commit/discard workflows (also exposed through MCP tools `team_create_status`, `team_create_commit_drafts`, `team_create_discard_drafts`, and `team_create_wait`).
- **Read-Only (Safe) mode**: optional mode in settings and MCP that allows inspecting a live Team Create session without sending outgoing edits.

## Usage

1. Sign in via the account menu in the top-right corner (see [AUTH.md](AUTH.md)).
2. Open a Team Create-enabled place from the Start Page or **File > Open from Roblox**.
3. Use the Collaborate panel to see connected editors and jump to a collaborator's camera.

## Team Chat

**Window > Collaboration > Team Chat** opens Rustudio's optional text chat for
the current live place. Messages are visible to Rustudio clients connected to
the same place; they do not appear in Roblox Studio or in the experience's
player chat. Relay connections are available in native builds. A relay must
be running for messages to reach collaborators on other computers.

Run the included relay on a trusted host:

```sh
RUSTUDIO_CHAT_RELAY_TOKEN='use-a-long-random-secret' \
  cargo run --release --bin rustudio-chat-relay
```

By default, the relay listens only on `127.0.0.1:8765`. Set
`RUSTUDIO_CHAT_RELAY_ADDR` to change the bind address. For use across
computers, put the relay behind a TLS reverse proxy and keep the relay bound
to loopback; do not expose its unencrypted WebSocket listener directly to the
internet.

In each Rustudio client, enter the relay URL (`wss://…` behind the TLS proxy,
or `ws://127.0.0.1:8765` for local testing) and the same shared token in the
Team Chat window, then connect. `RUSTUDIO_CHAT_URL` and `RUSTUDIO_CHAT_TOKEN`
can prefill those fields. The relay authenticates clients with that shared
token, keeps at most 100 recent messages per active room, and deletes room
history when its last client disconnects. Messages are limited to 512
characters and each client is rate-limited. The shared token authorizes relay
access; the relay does not independently verify the Roblox user ID or display
name supplied by a client.
