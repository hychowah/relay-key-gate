# key-gate

key-gate lets apps on this computer use API keys without holding them.

The real keys live in a file that only root can change and only key-gate's own
Linux user can read, so programs running as you, AI coding agents included,
cannot read them by opening files. Each app gets its own pass instead. The app
sends its requests to key-gate with the pass where the key would go. key-gate
checks the pass, checks that NordVPN is connected, puts in the real key, sends
the request on and returns the answer unchanged, streaming included.

key-gate listens only on `127.0.0.1:3280`, so only programs on this computer
can reach it. It sends requests only while NordVPN is connected; a firewall
rule keeps its user from sending over anything else.

It serves Anthropic, DeepSeek, OpenAI and Parallel (web search). Each app still
speaks its service's own API and picks its own model; key-gate is not a model
router.

## Security limits

Root and the gateway account can read the stored keys. The host must prevent
untrusted programs from gaining those privileges. On WSL, check whether
programs can use Windows interoperability to start a root session.

Anyone who can read a pass and reach the gateway can make requests with
the shared provider key until you cancel the pass. Protect pass files and
set usage limits with the provider where available.

## Build and install

You build key-gate as yourself; root only installs what you built and never
runs cargo or anything in `target/`. The build needs `build-essential` and
Rust from rustup.

1. As yourself, in a checkout of the reviewed main commit:

   ```bash
   cargo build --release --locked
   ```

2. From that checkout:

   ```bash
   sudo deploy/install.sh
   ```

   It refuses binaries that are missing, older than the sources, or have an
   RPATH or RUNPATH. It creates key-gate's own user (in the `nordvpn` group)
   and the store folder `/var/lib/key-gate`, copies the binaries to
   root-owned `/usr/local/sbin/key-gate` and
   `/usr/local/lib/key-gate/key-gate-serve`, installs the firewall rule and
   the `key-gate` systemd service, and restarts it. It ends with three
   lines, which should read:

   ```
   service: active
   firewall: table inet key_gate loaded
   nordvpn as key-gate: Status: Connected
   ```

3. Store the provider key, then create a pass for your app. This example
   creates a new file for a systemd service named `example`. Point its
   `EnvironmentFile=` at the file's absolute path.

   ```bash
   sudo key-gate set-key anthropic
   (
     set -eC
     umask 077
     mkdir -p "$HOME/.config/example"
     {
       printf 'ANTHROPIC_BASE_URL=http://127.0.0.1:3280\nANTHROPIC_API_KEY='
       sudo key-gate add example anthropic
     } > "$HOME/.config/example/key-gate.env"
   )
   ```

   Once the app works through key-gate, remove other copies of the provider
   key from app settings, shell startup files and environment variables.

To upgrade, repeat steps 1 and 2 in a fresh checkout of the new reviewed
commit. Keys and passes stay. The service starts on its own at boot and logs to the
journal: `journalctl -u key-gate`.

## Using it from an app

Give the app key-gate's address and its pass where it would take the
service's address and key. The Anthropic and OpenAI libraries read the
variables shown:

| Service | Address and pass |
|---|---|
| Anthropic | `ANTHROPIC_BASE_URL=http://127.0.0.1:3280` and `ANTHROPIC_API_KEY=<pass>` |
| DeepSeek | the app's base URL setting `http://127.0.0.1:3280/v1` and the pass as its Bearer key |
| OpenAI | `OPENAI_BASE_URL=http://127.0.0.1:3280/v1` and `OPENAI_API_KEY=<pass>` |
| Parallel | the app's MCP address `http://127.0.0.1:3280/mcp?tools=web_search,web_fetch` and the pass as its Bearer key |

The DeepSeek and OpenAI base URLs end in `/v1` because their clients expect
the version in the base URL; key-gate forwards the path unchanged.

The pass goes where the service's key goes: the `x-api-key` header for
Anthropic, `Authorization: Bearer <pass>` for the others. The pass
decides the service: key-gate sends the request to the service the pass was
added for, so a DeepSeek pass reaches DeepSeek even though OpenAI takes its
key in the same place.

The Parallel service is its hosted MCP server, `mcp.parallel.ai`, not its REST
API. Searches there use fast mode unless the app overrides it. Parallel bills
calls made with a key to your account; its free, keyless use needs no key-gate.

When key-gate refuses a request, the app's library reports a plain-text
reason, and no request has gone to the service:

- a wrong or cancelled pass, or a pass where its service does not take its
  key, gets 401: "key-gate does not know this pass: it is wrong or was
  cancelled";
- with NordVPN off, 503: "NordVPN is not connected, so key-gate refused the
  request. Connect NordVPN and try again" (key-gate asks NordVPN at most once
  a second, so in the second after NordVPN drops, the firewall rule stops a
  request instead and the app gets the 502 below);
- with no key stored for the service, 503 with the command that sets it;
- when the service cannot be reached, 502: "key-gate could not reach
  <host> (<reason>)";
- a request key-gate cannot read, such as a body without `Content-Length`
  or credentials in more than one place (`x-api-key` and Bearer), gets 400.

A refusal's body is its reason as `text/plain`. All but the 401 and the 502
carry `x-should-retry: false`, so the libraries do not retry what a retry
cannot fix.

key-gate takes one request per connection and answers with
`Connection: close`; the official libraries handle this on their own.
When the app closes its connection while key-gate waits on or relays the
service's answer, key-gate drops its request to the service at once, so
cancelling a request stops it there too. An app that closes only its sending
side after the request counts as gone, as with nginx's default.

### Asking whether key-gate holds the key

An app can ask whether key-gate holds its service's key by sending any
request for the path `/key-gate/status`, such as
`GET http://127.0.0.1:3280/key-gate/status`, with its pass in the usual
place. key-gate answers it itself, sends nothing to the service and does not
check NordVPN:

```
200 OK
Content-Type: application/json

{"service":"deepseek","key_set":true}
```

`service` is the service the pass belongs to, and `key_set` says whether
key-gate holds that service's key. A wrong pass gets the usual 401, and a
request key-gate cannot read the usual 400.

## Commands

Keys and passes change only through the `key-gate` command, run with sudo.
It refuses to run without root.

| Command | What it does |
|---|---|
| `sudo key-gate set-key <service>` | Asks for the service's key at a hidden prompt and stores it, replacing the old one |
| `sudo key-gate add <app> <service>` | Gives the app a new pass for the service and prints the pass, once |
| `sudo key-gate cancel <app>` | Cancels the app's pass; other apps keep working |
| `sudo key-gate list` | Shows which services have a key and which apps have a pass, never a key or pass |

`add` prints only the pass, so you can send it straight to a file only you
can read:

```bash
umask 077; sudo key-gate add <app> <service> > <file only you can read>
```

key-gate holds one key per service, which all of that service's apps share.
Cancelling a pass leaves the key and the other apps unchanged.

## More

- [docs/architecture.md](docs/architecture.md): where the code lives.
- [docs/development.md](docs/development.md): setting up a clone and the
  checks.
