# nmouse

A routing controller for [NMOS](https://specs.amwa.tv/nmos/) devices with a web UI. It shows the
senders and receivers in an NMOS registry as a matrix and connects them with a click. Changes made
elsewhere, for example by other controllers, show up without reloading the page.

Senders and receivers are grouped by device, and within it by the natural groups their manufacturer
defined (BCP-002-01).

Several connections can be switched at exactly the same time, now or at a given time. If one of the
devices refuses, none of them is switched.

Presets keep the connections and channel mappings of all or some devices. Recalling one first shows
what would change.

For devices that offer channel mapping (IS-08), it also shows and changes which input channels their
output channels get: the inputs page has the channels a device uses itself, usually those of its
receivers, and the outputs page the ones it sends.

For devices that report it (BCP-008-01 and BCP-008-02 via IS-12), it shows whether senders and
receivers actually work: the matrix highlights connections with problems, and the devices page has the
details.

nmouse needs an NMOS registry (IS-04 Query API). Senders and receivers are controlled via IS-05.

> **There is no login.** Everyone who can reach the web UI can change connections and channel
> mappings.

## Running

With Docker:

```sh
docker run --network host -v nmouse-data:/data babymotte/nmouse
```

Or with Docker Compose, using [compose.yaml](compose.yaml):

```sh
docker compose up -d
```

The image is available for amd64 and arm64. `docker build -t nmouse .` builds it from source.

Host networking lets nmouse find the registry via mDNS. It isn't needed if the registry is found via
unicast DNS-SD or configured.

From source, with Rust and Node.js installed:

```sh
(cd web-ui && npm ci && npm run build)
cargo run --release
```

Then open <http://localhost:8080>.

nmouse has to be able to reach the devices, not just the registry.

## Configuration

| Option | Environment variable | Default | |
|---|---|---|---|
| `--bind-address` | `NMOUSE_BIND_ADDRESS` | `0.0.0.0` | address of the web UI |
| `--port` | `NMOUSE_PORT` | `8080` | port of the web UI |
| `--data-dir` | `NMOUSE_DATA_DIR` | `./data` | where preferences are stored |
| `--registry-url` | `NMOUSE_REGISTRY_URL` | discovered | e.g. `http://registry:80` |
| `--dns-sd-domain` | `NMOUSE_DNS_SD_DOMAIN` | DNS search domains | where to look for a registry via unicast DNS-SD |

`RUST_LOG` changes what is logged, e.g. `RUST_LOG=nmouse=debug`.

What happens when connecting to an inactive sender, whether lost connections are restored, and the
registry can be changed in the preferences of the web UI.

## Limits

- Only RTP multicast can be routed. Other senders and receivers are listed.
- Authorization (IS-10) is not supported.
- Connections that are switched together need devices that support scheduled activations (IS-05) and
  whose clocks are right. nmouse has to be running at the scheduled time. The channel mappings of a
  preset are changed right after the connections, not at the same time.
- Presets don't include receivers of streams that are not in the registry. They identify senders and
  receivers by their ID, which some devices change when one is deleted and created again.
- Changes of a channel mapping by others show up if the device reports them to the registry. IS-08
  doesn't require that for outputs without a source. The inputs and outputs pages have a button to
  refresh.
- The health of senders and receivers is updated when it changes, but the counters, e.g. of lost
  packets, are only read every 10 seconds because devices don't report changes of them.
- Restoring lost connections doesn't include channel mappings.
- A device that disappears without unregistering stays listed until the registry drops it.

## Development

- `cargo run --example demo` starts nmouse with simulated devices.
- `NMOUSE_BACKEND=127.0.0.1:8080 npm run dev` in `web-ui` serves the web UI with hot reloading.
- Debug builds let everyone who can reach nmouse read and write worterbuch, without a token. In
  release builds it is read-only.
- `./check.sh` runs all checks.
- The types in `web-ui/src/types` are generated from the Rust ones by `cargo test`.

## License

[AGPL-3.0-or-later](LICENSE)
