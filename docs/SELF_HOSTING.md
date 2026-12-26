# Self-Hosting the Signaling Server

Relay clients use `ws://localhost:8080` by default. To use a self-hosted server, set the Signaling Server URL in the client Settings. For a public server, put a TLS-terminating reverse proxy in front of the Go server and configure clients with its `wss://` URL.

## Build and run

From the repository root:

```bash
cd server
go build -o relay-server .
./relay-server
```

For local tests, `--addr 127.0.0.1:0 --print-listen-addr` asks the OS for a free TCP port. The server writes its actual address to standard output on one line after binding. It keeps that socket open to serve requests. The startup log on standard error describes the requested address, which can still show port zero.

The server listens on `:8080` by default. Senders connect to `/ws` and are allocated a nameplate; receivers join `/ws/{nameplate}`. The health endpoint is `GET /health`, with `GET /api/health` as a compatibility alias.

## Configuration

The server reads these environment variables. Command-line flags override the environment values.

| Environment variable | Default | Command-line flag | Purpose |
| --- | --- | --- | --- |
| `RELAY_ADDR` | `:8080` | `--addr` | HTTP listen address |
| `RELAY_MAX_SESSIONS` | `1000` | `--max-sessions` | Maximum concurrent sessions |
| `RELAY_SESSION_TTL` | `10m` | `--session-ttl` | Session lifetime, as a Go duration |
| `RELAY_RATE_LIMIT` | `10485760` | `--relay-rate-limit` | Relay bandwidth limit in bytes per second |
| `RELAY_STUN_ADDR` | empty, off | `--stun-addr` | UDP address of the address responder, for example `192.0.2.7:3478`, or several with commas |
| `RELAY_TRUSTED_PROXIES` | empty, none | `--trusted-proxies` | Reverse proxies whose `X-Forwarded-For` is believed, as addresses or networks with commas, for example `127.0.0.1,::1` |

Example:

```bash
RELAY_ADDR=127.0.0.1:8080 \
RELAY_MAX_SESSIONS=1000 \
RELAY_SESSION_TTL=10m \
RELAY_RATE_LIMIT=10485760 \
./relay-server
```

The server does not terminate TLS itself. For public use, configure a reverse proxy to forward HTTP and WebSocket upgrades to the server, and restrict direct access to its listener as appropriate for your deployment.

## Behind a reverse proxy

The server tells each side the address it sees the other side at. Behind a proxy that is the proxy's address, for everybody. With `RELAY_TRUSTED_PROXIES` the server takes the client's address from the `X-Forwarded-For` header instead, but only on connections that come from an address on this list. Then each side learns the other's outside address, as it does without a proxy. Without the setting the header is ignored.

Two things must be true, or clients can claim any address:

- The proxy writes `X-Forwarded-For` itself, or adds the caller at the right end. It must not pass on what a client sent and add nothing.
- Only your proxies have the addresses on the list. Nobody else may connect from one of them, neither to the server nor to the proxy: a client with such an address is taken for a proxy, and what it wrote into the header itself is believed. So name single addresses rather than a network that clients are in too. With `127.0.0.1` the list includes every program on that machine.

For a proxy on the same machine, start the server with:

```bash
RELAY_ADDR=127.0.0.1:8080 RELAY_TRUSTED_PROXIES=127.0.0.1,::1 ./relay-server
```

Caddy needs nothing more. It sets the header itself and ignores what clients send:

```caddyfile
relay.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

nginx needs the header, the lines for WebSockets, and a longer timeout, because it closes a connection that is silent for 60 seconds and a sender may wait longer for the other side:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_read_timeout 15m;
}
```

- With several proxies in a row, name all of them, and let each one after the first add to the header (nginx: `$proxy_add_x_forwarded_for` instead of `$remote_addr`; Caddy: name the one in front in its own `trusted_proxies`). The server reads from the right and takes the first address that is not on the list. It counts a public address that you forgot as the client's.
- In a container, the proxy's address is the one on the container network, such as `172.18.0.2`. Give the proxy a fixed address there and name only that one: the whole network includes its gateway, and with some setups outside callers appear at the gateway. Do not publish the server's own port.
- On Fly, the last address in the header is one of your app's own public addresses, not the client's. Name all of them, IPv4 and IPv6 (`fly ips list`), as well as the address that Fly's proxy connects from. With only the second one, every client is told your app's address as the other side's. If you are not sure, leave the setting off. This was not tried on Fly.
- If the header is missing or unreadable, or names an address that nobody on the internet can have, such as a private one, the other side is told `0.0.0.0` with port 0, which means unknown, and never the proxy's address. The transfer goes on. The server logs this once, without an address.
- A wrong value stops the server at the start. So do `*`, host names and `0.0.0.0/0`.
- The port in the header is not used. The port that clients are told is the one the other side registered for QUIC. A router may use another one outside.
- The [address responder](#address-responder) uses UDP, which does not go through an HTTP proxy. Its UDP port must be open from the internet to the address in `RELAY_STUN_ADDR`, past the proxy. This setting does not change what it sees.
- No limit of the server counts by client address, apart from that of the address responder. Limit connections per client in the proxy if you need that.

## Address responder

With `RELAY_STUN_ADDR` set, the server also answers over UDP. It tells a client the address and port it is seen at from outside, in the standard STUN format (RFC 8489). It is not a full STUN server: it takes Binding requests over UDP and nothing else. Clients with "Try direct connections between homes" on ask it. They ask the host of the signaling URL on port 3478 over IPv4, so use that port. The server must be outside both homes: one inside a home sees that home's computers at their inside addresses, which are of no use to the other side.

- The host must let UDP in on that port. An HTTP reverse proxy does not forward UDP, so clients reach this port directly.
- In each one-second window a source gets at most 10 answers, and the server gives at most 2,000 in all. Anything else is dropped without an answer. Senders of UDP can be forged. Someone who keeps sending that way can use up the 2,000 for everyone, or the 10 of one client. While that lasts, those clients get no answer and use the relay.
- It never logs or stores client addresses. It holds the ones from the current one-second window in memory, only to count answers, and forgets them when the window ends.
- Name an address that the machine itself has, or several with commas between them: `192.0.2.7:3478,[2001:db8::7]:3478`. The server does not start with `:3478` or `0.0.0.0:3478`, because an answer could then leave from another address than the one that was asked, and the client would drop it. Some hosts want UDP on one address of their own; use the one they name.
- In a container, name the container's own address or host name. The network in front must keep the client's source address. If it puts its own there, every client is told that one.
- If an address cannot be read from for about a second, the server stops answering on it until a restart and logs `address responder on ... stopped`. The health check does not show this.
- A request with an attribute that the server is required to understand gets the standard's error 420, because it understands none.

## Health check

```bash
curl -fsS http://localhost:8080/health
```

The response reports server health and the current active-session count.

## Operational notes

- Sessions are held in memory and are not shared across server instances.
- Configure the client URL with `wss://` when the reverse proxy provides TLS.
- The signaling server forwards peer signaling and relayed ciphertext. It can see participant network addresses, nameplates, timing and frame sizes. It never receives the words of a code, which are the secret part of the SPAKE2 password, and peer messages, including file names and checksums, are sealed end to end.
- The server advertises protocol 3.0.0. Clients reject signaling messages and file offers that advertise 2.x. Upgrade the server and every client together.
- Choose session and relay limits for the capacity of the host. The defaults are configuration values, not a capacity guarantee.
