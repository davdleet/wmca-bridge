# wmca-bridge

A 32-bit Windows service, written in Rust, that wraps the NH Namuh (나무) Open API
DLL (`wmca.dll`) and exposes it as an HTTP and WebSocket API.

The vendor DLL is 32-bit, uses the stdcall convention, speaks cp949, and delivers
every result as a Windows message to a window handle. That makes it awkward to use
from anything except a 32-bit Windows GUI program. This bridge hides all of that:
strategy code in any language, on any machine, talks JSON over HTTP and receives
real-time events over a WebSocket.

This is a personal project. It is not affiliated with or endorsed by
NH Investment & Securities. The vendor DLL and SDK are not included; download them
from the broker's Open API page and agree to its terms yourself.

## How it works

```
HTTP / WebSocket clients
        |
   axum server (tokio, async)
        |   mpsc command channel          broadcast event channel
        v                                        ^
   WMCA thread: hidden message-only window + Win32 message pump
        |
     wmca.dll  (32-bit, stdcall, cp949)
```

- **One dedicated OS thread owns the DLL.** It creates a hidden message-only
  window and runs the message pump. Every DLL call happens on this thread.
- **Commands go in over an mpsc channel**, each with a oneshot channel for its reply.
- **Events come out over a broadcast channel.** The window procedure decodes each
  `CA_*` message into a typed `Event`, and every WebSocket subscriber gets a copy.
  A slow subscriber receives a "lagged" marker and keeps its connection.
- **Struct layouts are checked at compile time.** The Rust mirrors of the SDK's C
  structs carry size assertions, so a layout mistake fails the build.
- **Credentials stay inside the bridge.** They are read from the environment at
  startup. The account password is hashed by the DLL and never travels over HTTP
  in plain text.

## API

`/healthz` is public. Everything else needs `Authorization: Bearer <BRIDGE_AUTH_TOKEN>`,
compared in constant time.

| Method | Path | What it does |
|---|---|---|
| GET | `/healthz` | Liveness probe |
| GET | `/v1/status` | Connection state |
| POST | `/v1/connect` | Log in with the credentials loaded at startup |
| POST | `/v1/disconnect` | Log out |
| POST | `/v1/tr/{tr_code}` | Run a transaction or inquiry; input and output blocks are base64 of the raw cp949 bytes |
| POST | `/v1/subscribe/{bc_code}` | Start a real-time feed for a list of codes |
| POST | `/v1/unsubscribe/{bc_code}` | Stop a real-time feed |
| POST | `/v1/sign/account-pwd` | Get the DLL's hash of the account password for an account index |
| GET | `/v1/events` | WebSocket stream of every decoded event |

## Build

Requires Rust with the 32-bit MSVC target:

```
rustup target add i686-pc-windows-msvc
cargo build --release
```

The target is fixed to `i686-pc-windows-msvc` in `.cargo/config.toml`, because the
DLL cannot be loaded by a 64-bit process.

## Run

Copy `.env.example` to `.env` and fill it in. `WMCA_BIN_DIR` must point at the folder
that holds `wmca.dll`; it defaults to `./bin`.

```
cargo run --release
curl http://127.0.0.1:7801/healthz
```

## Tests

```
cargo test
```

Unit tests cover event decoding, cp949 handling, and request validation. The HTTP
smoke test starts the real binary and checks authentication and validation. It needs
`wmca.dll` to be present, and it never logs in to a live account.
