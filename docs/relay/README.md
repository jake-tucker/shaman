# Running a Relay

A **relay** connects Shaman servers and phones behind firewalls, across NAT, or on networks that only
allow outbound HTTPS. Each side opens a WebSocket. The relay forwards encrypted bytes for HTTP/2
or whole QUIC datagrams for HTTP/3. The pairing authenticates both endpoints and protects their
traffic end to end. The relay admits users by GitHub login and joins only machines on the same account.

TCP alone carries both join types. [Optional UDP](#optional-udp) lets either leg of a packet
join carry datagrams independently and helps enrolled machines find a direct path. A phone
following live work can keep a validated relay backup for a direct HTTP/3 connection. TCP loss on either WebSocket leg can
delay every stream. See [how to upgrade](#upgrading-from-unstable-2-to-unstable-3).

This guide is for whoever runs one: yourself, for your own machines, or a company, for its people. You run your
own Relay; the Shaman project runs none, there is no default Relay address in Shaman, and a running Relay depends on
nothing the Shaman project operates — only on its own machine and GitHub. [The configuration
reference](configuration.md) describes every setting, and [`shaman-relay.toml`](shaman-relay.toml) is a complete,
commented example.

- [What you need](#what-you-need)
- [Installing the Relay](#installing-the-relay)
- [Registering a GitHub App](#registering-a-github-app)
- [Installing the app on an organization](#installing-the-app-on-an-organization)
- [Writing the admission rules](#writing-the-admission-rules)
- [Configuring the Relay](#configuring-the-relay)
- [Optional UDP](#optional-udp)
- [Behind a reverse proxy](#behind-a-reverse-proxy)
- [Serving HTTPS itself](#serving-https-itself)
- [The network](#the-network)
- [Running it as a service](#running-it-as-a-service)
- [Running it in a container](#running-it-in-a-container)
- [The operator's commands](#the-operators-commands)
- [Local status](#local-status)
- [The connection log](#the-connection-log)
- [Caps](#caps)
- [Requiring a fresh login](#requiring-a-fresh-login)
- [Keeping the GitHub App working](#keeping-the-github-app-working)
- [Backups](#backups)
- [When its records cannot be written](#when-its-records-cannot-be-written)
- [Versions and upgrades](#versions-and-upgrades)
- [Using the Relay from Shaman](#using-the-relay-from-shaman)

## What you need

- A machine to run the Relay on — Linux, macOS or Windows — or somewhere to run a Linux container. The Relay is one
  process with its records in a SQLite file; it needs no database server or other service.
- An address for it that every Server can reach over HTTPS, such as `https://relay.example.com`.
- A certificate for that address: served either by a reverse proxy in front of the Relay, or by the Relay itself
  from certificate files you give it. The Relay never obtains a certificate itself.
- A GitHub account that can register a GitHub App, and, to admit an organization's members, an owner of that
  organization to install the app on it.
- An accurate clock on the Relay's machine. The Relay signs short-lived tokens as its GitHub App, and GitHub
  refuses them from a clock that is wrong by more than a minute or so. Keep NTP running.

## Installing the Relay

The Relay is released apart from Shaman, with a version of its own (see [Versions and upgrades](#versions-and-upgrades)).
**No Relay has been released yet.** Until one is, build it from source, from a checkout of the repository:

```sh
cargo build --locked --profile dist --package shaman-relay
# target/dist/shaman-relay
```

Each Relay release will be published as one of the repository's GitHub releases, tagged `shaman-relay-vX.Y.Z` — never
marked the repository's latest release, which stays Shaman's — with:

- an archive for each platform — `shaman-relay-vX.Y.Z-<target>.tar.gz`, or `.zip` on Windows — holding the
  `shaman-relay` binary, this guide, the configuration reference and the example configuration, for
  `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc` and
  `aarch64-pc-windows-msvc`;
- a Linux container image for `amd64` and `arm64`, `ghcr.io/jake-tucker/shaman-relay:X.Y.Z`.

Once there is a release, build from its tag, or take its archive for your platform. Either way, put the binary
somewhere on the machine's `PATH`, such as `/usr/local/bin/shaman-relay`.

`shaman-relay --version` says the Relay's version and the versions of the Relay protocol it speaks:

```console
$ shaman-relay --version
shaman-relay 0.1.5 (Relay protocol unstable-3)
```

## Registering a GitHub App

Users log in to the Relay with GitHub, through a GitHub App that you register for your Relay. The app is how GitHub
knows your Relay: it is what users see when they log in, and what an organization installs to let the Relay check
who its members are. It needs no server of its own and receives nothing from GitHub. Every Relay has its own app:
the Shaman project publishes none.

Logging in uses GitHub's *device flow*: Shaman shows its user an address and a short code, and they enter the code at
that address on any device. The Relay never sees anyone's password, keeps no GitHub token of anyone's, and needs no
client secret.

1. Choose who owns the app. An app owned by an **organization** is managed by its owners; one owned by **your own
   account** is managed by you. If the Relay is for one company, register the app under the company's organization.
   - Under an organization: *Organization settings → Developer settings → GitHub Apps → New GitHub App*, or
     `https://github.com/organizations/<organization>/settings/apps/new`.
   - Under your account: *Settings → Developer settings → GitHub Apps → New GitHub App*, or
     `https://github.com/settings/apps/new`.
2. Fill in the form:
   - **GitHub App name**: whatever users should see as they log in, such as `Example Corp Shaman Relay`. GitHub
     requires it to be unique across GitHub.
   - **Homepage URL**: required by GitHub but unused by the Relay; your company's site, or the Relay's address.
   - **Callback URL**: leave empty. The device flow uses none.
   - **Expire user authorization tokens**: leave **ticked**. The Relay reads who logged in with the token GitHub
     gives it and then discards it, but cannot revoke it without a client secret, so an expiring token is one
     that soon stops being anyone's.
   - **Request user authorization (OAuth) during installation**: leave **unticked**.
   - **Enable Device Flow**: **tick it**. Without it, every login is refused, and Shaman says device login is not
     enabled for the Relay's app.
   - **Setup URL**: leave empty.
   - **Webhook**: untick **Active**. The Relay receives nothing from GitHub; it asks GitHub on its own schedule.
3. **Permissions**: open *Organization permissions* and set **Members** to **Read-only**. Give it nothing else: no
   repository permissions, no account permissions. The Relay uses this one permission to check whether a user is a
   member of an organization the admission rules name, private members included. A Relay that admits named users
   alone uses no permission at all, but granting Members now saves every organization owner accepting a changed
   permission later.
4. **Where can this GitHub App be installed?**
   - **Only on this account** if the app's owner is the one organization whose members the Relay admits.
   - **Any account** if it must be installed on any other organization — an app registered under your own account
     to admit a company's members, or one Relay admitting several organizations.
5. *Create GitHub App*.
6. On the app's page, note its **Client ID**, which starts `Iv`. That — not the numeric *App ID* — is what the
   Relay is given as `github_client_id`.
7. Under *Private keys*, *Generate a private key*. GitHub downloads a `.pem` file. Put it on the Relay's machine
   where only the Relay's user can read it — owned by that user, mode `0600` — such as
   `/etc/shaman-relay/github-app.pem`, and give its path as
   `github_private_key_file`. The Relay signs as the app with it to check organizations' members; it is not needed
   to admit named users alone. Anyone holding it can act as the app, so keep it as you would a password, and delete
   it from GitHub if it leaks, generating another. Do not generate a client secret: the Relay takes none.

## Installing the app on an organization

To admit an organization's members, the app must be installed on that organization, by an **owner of the
organization**. Installing it on a personal account does not let the Relay check an organization's members.

- Where the app is owned by the organization itself, an owner opens the app's settings and chooses *Install App*,
  then the organization.
- Otherwise, an owner of the organization opens the app's public page, `https://github.com/apps/<app-name>`, and
  chooses *Install*, then the organization. A member who is not an owner can only request the installation, which
  an owner must approve.

GitHub shows what the app asks for — read access to the organization's members — and the owner approves it. The
app asks for no access to any repository. Install it on each organization the admission rules name.

## Writing the admission rules

A Relay admits nobody until it is told who, and warns as it starts that it admits nobody. It admits anyone either
rule names:

```toml
# By GitHub username: for yourself, or a few people.
admit_users = ["octocat", "mona"]

# By GitHub organization: every member, private members included. Needs the app installed on each,
# and github_private_key_file.
admit_organizations = ["example-corp"]
```

- **Named users** are looked up at GitHub once, as the Relay first starts naming them, and kept by GitHub's numeric
  ID for them. Whoever went by the name then is admitted by it ever after, so a username given up and claimed by
  someone else admits nobody new. The binding is kept even after the name is taken out of the rules, so putting it
  back names the same person. The Relay refuses to start naming a user GitHub knows nobody by, or while GitHub
  cannot be asked about a name it has not looked up yet.
- **Organizations** are checked as each user logs in, and again for every Account every `recheck_minutes` (15
  unless set), through the app's installation on the organization. Someone removed from the organization is cut off
  at the next check — every Server of theirs refused, and every connection joined for them closed. Each check is
  about one request of GitHub for each Account and organization, and GitHub allows an installation at least 5,000 an
  hour, more for a large organization; a Relay with thousands of Accounts should raise `recheck_minutes`. The Relay
  checks every organization as it starts and refuses to start with one it cannot check, saying which and why —
  GitHub not answering included — so a mistake fails loudly rather than admitting the wrong people, or nobody.
  Once running, it keeps its Accounts while GitHub does not answer, and refuses new logins it cannot check. As it
  starts, though, an Account it cannot check — GitHub answering for the app's installation on the organization but
  not for that user's membership, say — stands on nothing until a check decides it, since a member removed just
  before the Relay stopped might otherwise be served again: it is not lapsed, and nothing of it is written, but its
  Servers are refused as the Relay being unavailable for now, and the Relay asks GitHub about it again every 30
  seconds — no sooner than GitHub's limits allow — until it can tell, saying on standard error how many Accounts it
  is waiting on. Users `admit_users` names are admitted without asking GitHub anything, so an outage holds up only
  the Accounts it leaves undecided.
- **Taking a name out of the rules** lapses, as the Relay next starts, the Accounts it alone admitted: their Logins
  are refused. Putting the name back does not restore them by itself: once the rules admit the user again, one
  fresh login from any of the Account's Servers restores every Login under it. The rules are the whole truth of who
  may use the Relay.

## Configuring the Relay

Start from [`shaman-relay.toml`](shaman-relay.toml) and save it as `/etc/shaman-relay/shaman-relay.toml` (or wherever you
like). At the least it says:

```toml
database = "/var/lib/shaman-relay/shaman-relay.db"
public_address = "https://relay.example.com"
listen_http = "127.0.0.1:8080"              # or listen_https and the certificate files
trusted_proxies = ["127.0.0.1", "::1"]
github_client_id = "Iv23li..."
github_private_key_file = "/etc/shaman-relay/github-app.pem"
admit_organizations = ["example-corp"]
```

**`public_address` must be exactly the address your users add to Shaman** — scheme, host, port and path. Each Server
proves itself to the Relay for the address it knows the Relay by, and the Relay refuses a proof made for any other.
Behind a reverse proxy, it is the proxy's address. A Relay is known by its address: moving it to another means
every user adding it again and logging in again.

Run it:

```sh
shaman-relay --config /etc/shaman-relay/shaman-relay.toml run
```

Every setting can be given as a flag as well, which overrides the file — `--public-address`, `--listen-http`, and so
on — and the file can be named by `SHAMAN_RELAY_CONFIG` instead of `--config`. The Relay refuses a configuration it
cannot use, saying what is wrong and where — a misspelled key among them, so a typo cannot quietly admit nobody, or
everybody — and exits with status 1. It refuses settings, and files they name, before it opens its database; a name
in the admission rules that GitHub cannot look up only once it has. [The configuration reference](configuration.md)
has every setting, its default, and everything the Relay refuses.

The Relay says on standard error when it is ready, and where it listens:

```text
2026-10-05T09:00:00.000000Z  INFO shaman_relay: Relay ready address=127.0.0.1:8080
```

It stops on Ctrl-C, and on Unix on `SIGTERM`, ending every connection it carries and writing the connection log's
last lines before it exits. Servers reconnect on their own once it is back.

## Optional UDP

Keep the HTTPS endpoint and both WebSockets open in every deployment. They carry control,
HTTP/2 byte joins and any packet leg without working UDP. The two machines can upgrade in
either order on `unstable-3`. An older machine offering no formats keeps using WebSocket.

| Deployment | Relay settings in addition to HTTPS or the protected proxy backend | Incoming traffic |
| --- | --- | --- |
| TCP only | Omit both UDP settings | TCP 443 to the TLS terminator |
| Mixed, DNS example | `listen_udp = "0.0.0.0:443"` and `public_udp_address = "relay.example.com:443"` | Also permit UDP 443 to the relay |
| Mixed, IPv4 example | `listen_udp = "0.0.0.0:9000"` and `public_udp_address = "192.0.2.1:9443"` | Also forward UDP 9443 to relay UDP 9000 |
| Mixed, IPv6 example | `listen_udp = "[::]:9000"` and `public_udp_address = "[2001:db8::1]:9000"` | Also permit UDP 9000 to the relay |

Replace the example host or IP with the externally reachable address. Use the same settings behind
a [WebSocket proxy](#behind-a-reverse-proxy). Route UDP separately, preserving source
addresses and the return mapping. An HTTP/3 proxy listener cannot share that UDP socket.
With the sample configuration the DNS and IPv4 examples use these flags respectively

```sh
shaman-relay --config shaman-relay.toml run --listen-udp 0.0.0.0:443 --public-udp-address relay.example.com:443
shaman-relay --config shaman-relay.toml run --listen-udp 0.0.0.0:9000 --public-udp-address 192.0.2.1:9443
```

For the [container example](#running-it-in-a-container), add the two IPv4 settings inside
the mounted file and add `--publish 9443:9000/udp` before the image name, or
`- "9443:9000/udp"` under Compose `ports`. Keep the TCP backend private. Check the host
firewall, cloud rules, container network and return route separately. Permit 1,232 bytes of
UDP payload in each direction. A smaller path falls back independently on that leg.
On a dual-stack host check HTTPS over both A and AAAA. One UDP destination is advertised. For a dual-stack name, forward both families to the same shard.
Test from each family separately. A machine without a route to that address keeps WebSocket.
Do not assume an IPv6 wildcard also receives IPv4 or that TCP forwarding includes UDP.

### Routing and deployment checks

Keep one authoritative process per account. On every WebSocket, including recovery,
preserve the full `Shaman-Server-Fingerprint` and route both machines by their account
mapping. Hashing each fingerprint independently can split the pair. The relay compares
the header with Hello and verifies proof and current logins. Use a separate advertised
UDP endpoint per shard, or a datagram router with the live opaque 11-byte hint following
the format byte mapped to its issuing shard. The built-in table is process-local. A
shared front end would need that ephemeral mapping from the issuer. A hint grants no
access. Drop unknown hints, keep them out of logs and storage, and test misrouting
with synthetic accounts.

1. Use two consenting, enrolled machines on different networks with current logins on
   one admitted account. Enable serving and relay access. Verify the public certificate
   chain and hostname and require TLS 1.3 with X25519MLKEM768 at every terminator.
   Check that a classical-only handshake fails. Check the proxy preserves the upgrade and
   full fingerprint. A missing or changed fingerprint must fail admission.
2. Start TCP only. Temporarily block direct paths between the test machines. Open live
   work and verify an authenticated read and a subsequent update through relay HTTP/3.
   Check [local status](#local-status) on the owning shard. Expect a packet association,
   two WebSockets and disabled UDP. A byte join alone does not exercise this check.
3. Restart with the two UDP settings and reconnect. Compare the actual bound address and
   advertised port with the forwarding rule. Generate work in both directions. Check
   `udp.last_data_from` on an isolated shard and each device's local carrier where shown.
   Block only the joining machine's relay UDP, then repeat with only the serving machine
   blocked and with both blocked. Keep HTTPS up. Expect new updates on the same subscription
   and WebSocket traffic on each blocked leg. Repeat with one older machine. After restoring
   reachability use a fresh join to check UDP again.
4. Allow direct traffic and keep the serving listener open. With both reflections available
   and the app open, check for a validated direct handoff where NAT permits, first on the
   session list and then while reading a session. Keep phones in the foreground. Close the
   listener and check fallback. Check restricted status during standby and recovery, then
   end the join and verify one anonymous summary. Compare counts and outcomes only. Keep
   addresses, pins, account details, candidates, credentials and traffic captures private.

### Retiring a UDP format

For an immediate fleet fallback remove both UDP settings and restart affected relays.
Allow for reconnection. Blocking a port alone leaves credentials issued. For a rolling
replacement ship readers first, enable the replacement alongside the old format, then
stop offering the retired format on either side. A live withdrawal invalidates that
leg's keys. With no common format it uses WebSocket. Confirm mixed pairs, recovery with
fresh credentials and rejection of old packets before removing the old reader. Keep
`unstable-3`, the HTTPS address, account database, identities and logins unchanged.

## Behind a reverse proxy

With `listen_http`, the Relay listens for plain HTTP, and a reverse proxy in front of it serves HTTPS at the public
address. Servers speak WebSocket to the Relay at `/connect` beneath its address, so the proxy must pass on WebSocket
upgrades and leave the connection open for as long as it lasts:

- **TLS terminator (`unstable-3`)**: on Relay protocol `unstable-3`, every Shaman server and thin client requires
  **TLS 1.3** with hybrid post-quantum key exchange **`X25519MLKEM768`** alone on the outer HTTPS connection to a
  relay, with **no TLS 1.2 and no classical fallback or retry**. Any reverse proxy, load balancer, or TLS-inspecting
  proxy terminating TLS in front of the relay must restrict the public endpoint to TLS 1.3 and
  `X25519MLKEM768` alone. A terminator offering only classical key exchange (`X25519`, `P-256`) or TLS 1.2 fails
  the handshake without downgrade. Ordinary public web PKI certificate verification against the operating system's
  trust store, loopback `http://` exceptions, and the relay's own outbound HTTPS requests to GitHub are unchanged.
- **Upgrade**: pass on the `Upgrade` and `Connection` headers, over HTTP/1.1 to the relay.
  Forward the full 64-digit `Shaman-Server-Fingerprint` unchanged on every upgrade.
- **Timeouts**: a serving machine keeps separate byte and packet waits, plus connections for
  each Remote it keeps in view through it, which can stay quiet for hours, and a login waits on its user. The Relay
  sends a WebSocket ping on any connection it has sent nothing on for 20 seconds (`keepalive_seconds`) — a Server
  waiting to be reached, one logging in, however long its user or GitHub takes, and either side of a joined
  connection carrying nothing — and Servers keep their own connections alive too, so an idle timeout of a minute or
  more works; but set the proxy's timeouts comfortably above that.
- **No buffering**: the proxy passes bytes on as they come.
- **Request headers**: the proxy passes on the headers of the request that opens the connection, among them
  `Shaman-Server-Fingerprint`, by which each Server names its identity key's fingerprint. The Relay refuses a
  connection that does not name it. Keep this header intact at every proxy.
- **The client's address**: the proxy names the address it forwards for in `X-Forwarded-For`, and you name the
  proxy in `trusted_proxies`, so [the identified connection log](#the-connection-log) names each Server's own address. The
  Relay believes the header from the proxies you name and from nothing else, so a Server cannot forge it.

**nginx** (built against OpenSSL 3.5+ or BoringSSL for `X25519MLKEM768` on `unstable-3`):

```nginx
server {
    listen 443 ssl;
    server_name relay.example.com;
    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;
    ssl_protocols       TLSv1.3;
    ssl_ecdh_curve      X25519MLKEM768;

    location = /connect {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 300s;
        proxy_send_timeout 300s;
        proxy_buffering off;
    }
}
```

For the proxy above, use these relay settings.

```toml
public_address = "https://relay.example.com"
listen_http = "127.0.0.1:8080"
trusted_proxies = ["127.0.0.1", "::1"]
```

A load balancer or firewall on the way that closes idle connections — many close them after a minute — is kept
from closing the Relay's by its pings; set `keepalive_seconds` well below the shortest idle timeout on the way.

A Relay at a path beneath its host, such as `https://example.com/relay`, is reached at `/relay/connect`, which the
proxy passes on to the Relay as `/connect`; in nginx, `location = /relay/connect { proxy_pass
http://127.0.0.1:8080/connect; … }`.

## Serving HTTPS itself

With `listen_https`, the Relay serves HTTPS itself from a certificate chain and its private key in PEM files —
`fullchain.pem` and `privkey.pem`, as certbot writes them, or as your certificate authority issues them:

```toml
public_address = "https://relay.example.com"
listen_https = "0.0.0.0:443"
tls_certificate_chain_file = "/etc/shaman-relay/fullchain.pem"
tls_private_key_file = "/etc/shaman-relay/privkey.pem"
```

On `unstable-3`, the built-in HTTPS listener enforces **TLS 1.3** with hybrid post-quantum **`X25519MLKEM768`** key
exchange and 256-bit AEAD cipher suites alone (no TLS 1.2 and no classical key-exchange fallback), while continuing to
serve ordinary RSA or ECDSA public web PKI certificates from the PEM files you provide. The Relay reads the files as it starts,
refusing to start with files it cannot serve from, and reads them again every minute: where they have changed, and
both can be read, hold a certificate and a key, and the key is the first certificate's own, it serves what they hold
to every new connection, with no restart. Anything else it passes over, going on serving the certificate it had and
saying why on standard error. Connections already open keep the certificate they began with.

So renewing is replacing the files — whole. The Relay cannot tell a file still being written from a finished one: a
chain caught after its first certificate but before the certificates that issued it would be served as it stands,
where the key has not changed. So write each new file beside the old one and rename it into place, which replaces it
at once. With certbot, a deploy hook such as `/etc/letsencrypt/renewal-hooks/deploy/shaman-relay` does that, leaving
the key readable by the Relay's user alone:

```sh
#!/bin/sh
set -e
cd /etc/shaman-relay
install -m 0644 "$RENEWED_LINEAGE/fullchain.pem" fullchain.pem.new
install -m 0600 -o shaman-relay "$RENEWED_LINEAGE/privkey.pem" privkey.pem.new
mv -f fullchain.pem.new fullchain.pem
mv -f privkey.pem.new privkey.pem
```

Port 443 is privileged on Linux: the systemd unit below grants the Relay that one capability when it serves HTTPS
there. Or listen at another port, such as `0.0.0.0:8443`, and make the public address `https://relay.example.com:8443`
— remembering that some networks allow HTTPS out on port 443 alone.

## The network

What a network must allow, and nothing more:

- **From every Server to the Relay**: outbound HTTPS — TCP to the Relay's public address, on port 443 unless the
  address names another. All WebSockets use that one HTTPS address and port. A
  Server reaches it through the system's HTTP proxy where one is set, and verifies the Relay's certificate against
  the operating system's trust store, so a TLS-inspecting proxy whose certificate authority the machine trusts
  works, as long as it passes WebSocket upgrades on and (on `unstable-3`) supports TLS 1.3 with `X25519MLKEM768`.
  Shaman never retries a failed `X25519MLKEM768` handshake with classical key exchange.
- **From the Relay to GitHub**: outbound HTTPS to `github.com` and `api.github.com`, on port 443, for logins and
  admission checks — through the system's HTTP proxy where one is set (`HTTPS_PROXY`). This follows ordinary
  outbound HTTPS policy and is unaffected by the `X25519MLKEM768`-only requirement on client-to-relay connections.
- **To the Relay**: inbound to the port it listens at, from the reverse proxy, or from the Servers where it serves
  HTTPS itself.
- **To the Servers**: nothing inbound. A Server Serving through a Relay needs no listening port open at all.

## Running it as a service

On Linux, with systemd. Make a user for it, its configuration directory, and the unit:

```sh
sudo useradd --system --home-dir /var/lib/shaman-relay --shell /usr/sbin/nologin shaman-relay
sudo install -d -m 0750 -g shaman-relay /etc/shaman-relay
# The configuration, readable by the Relay's group:
sudo install -m 0640 -g shaman-relay shaman-relay.toml /etc/shaman-relay/
# The GitHub App's private key — and the certificate's, where the Relay serves HTTPS itself — readable by the
# Relay's user alone:
sudo install -m 0600 -o shaman-relay github-app.pem /etc/shaman-relay/
```

A private key file its group or anyone else may read or change is warned of as the Relay starts.

`/etc/systemd/system/shaman-relay.service`:

```ini
[Unit]
Description=Shaman Relay
Wants=network-online.target
After=network-online.target

[Service]
User=shaman-relay
Group=shaman-relay
ExecStart=/usr/local/bin/shaman-relay --config /etc/shaman-relay/shaman-relay.toml run
Restart=on-failure
RestartSec=5s
# /var/lib/shaman-relay, where the database lives, made and kept writable for the Relay.
StateDirectory=shaman-relay
StateDirectoryMode=0700
# Serving HTTPS itself on port 443:
#AmbientCapabilities=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now shaman-relay
journalctl -u shaman-relay -f
```

Every way of running the Relay names the `run` command. The connection log, on standard output, and the Relay's
diagnostics, on standard error, both go to the journal. To keep the connection log in a file of its own instead, add
`LogsDirectory=shaman-relay` and `StandardOutput=append:/var/log/shaman-relay/connections.log`.

A Relay that cannot start — GitHub not answering as it checks an organization, say — exits with status 1, and
systemd starts it again after `RestartSec`.

## Running it in a container

The image runs `shaman-relay run` as an unprivileged user, reads its configuration from
`/etc/shaman-relay/shaman-relay.toml` (`SHAMAN_RELAY_CONFIG` names it), and keeps its records in the volume at
`/var/lib/shaman-relay`. Until a Relay release publishes the image at `ghcr.io/jake-tucker/shaman-relay`, build it yourself
from the root of a checkout of the repository with the Dockerfile beside the Relay's code, and use `shaman-relay` in
place of the image's name below:

```sh
docker build --file crates/shaman-relay/Dockerfile --tag shaman-relay .
```

Inside the container, the Relay listens on every address, so Docker can reach it:

```toml
database = "/var/lib/shaman-relay/shaman-relay.db"
public_address = "https://relay.example.com"
listen_http = "0.0.0.0:8080"
# The network Docker connects the proxy on the host through.
trusted_proxies = ["172.16.0.0/12"]
github_client_id = "Iv23li..."
github_private_key_file = "/etc/shaman-relay/github-app.pem"
admit_organizations = ["example-corp"]
```

```sh
docker volume create shaman-relay
docker run --detach --name shaman-relay --restart unless-stopped \
    --publish 127.0.0.1:8080:8080 \
    --volume shaman-relay:/var/lib/shaman-relay \
    --volume /etc/shaman-relay:/etc/shaman-relay:ro \
    ghcr.io/jake-tucker/shaman-relay:0.1.0
```

Or with Compose:

```yaml
services:
  relay:
    image: ghcr.io/jake-tucker/shaman-relay:0.1.0
    restart: unless-stopped
    ports:
      - "127.0.0.1:8080:8080"
    volumes:
      - relay-records:/var/lib/shaman-relay
      - /etc/shaman-relay:/etc/shaman-relay:ro
volumes:
  relay-records:
```

The files in `/etc/shaman-relay` must be readable by the container's user, UID 65532 — the private keys by it alone:
`sudo chown 65532 /etc/shaman-relay/github-app.pem && sudo chmod 0600 /etc/shaman-relay/github-app.pem`. To serve HTTPS
from the container itself, mount the certificate files there too, listen at `0.0.0.0:8443`, and publish
`443:8443`.

`docker logs shaman-relay` shows both logs; `docker logs shaman-relay 2>/dev/null` shows the connection log alone.
`docker stop` sends `SIGTERM`, on which the Relay stops as it does on Ctrl-C.

The operator's commands run inside the container, as its user, on the same records:

```sh
docker exec shaman-relay shaman-relay logins list
```

## The operator's commands

Beside its configuration file, the Relay's command line is its only administrative interface. Give the commands the
same configuration as `run` — `--config`, or `SHAMAN_RELAY_CONFIG` — so they work on the same database, and run them
as the Relay's user, which must be able to write the database and the files beside it:

```sh
sudo -u shaman-relay shaman-relay --config /etc/shaman-relay/shaman-relay.toml accounts list
```

They work whether or not the Relay is running; they never carry the database forward to a newer version, which only
`run` does.

- `accounts list` lists every Account: its user's identity provider (`github`), their ID there — at GitHub, a
  number nobody else will ever have — their username as of their latest login, how many Logins stand under it, and
  whether it has lapsed.
- `logins list` lists every Login: its Server's key fingerprint, the hostname the Server reported, its Account,
  and when it was formed.
- `accounts remove github <id>` removes an Account and every Login under it.
- `logins remove <fingerprint>` removes one Login — a lost laptop, say — named by its fingerprint or as much of
  the beginning of it, at least 8 characters, as no other Login's shares.

`--json` prints a list as JSON for a script. A removal is refused from the moment it is made, and the command returns
once the running Relay has cut every connection that stood on what was removed. It waits for that 10 seconds unless
`--wait <seconds>` says otherwise; past it, the removal stands but the command exits with status 3. A Server whose
Login is removed reads **login needed** in Shaman, and logs in again to come back. Nothing the Relay does ends a
Pairing: a Remote with a direct way goes on working.

Removing an Account does not keep anyone out: anyone the admission rules admit may log in again, as a new Account.
To keep someone out, take them out of the rules — or out of the organization.

Exit status: 0 when the command did as asked; 1 when it could not, saying why on standard error; 2 when its command
line cannot be read; 3 when a removal was made but the running Relay did not confirm the cut in time.

## Local status

Run these commands as the user running the relay, with the same database path or configuration.

```sh
shaman-relay --config shaman-relay.toml status
shaman-relay --config shaman-relay.toml status --json
```

Each request reads one process. Run it on each shard to see that shard's load. The command uses a
local Windows named pipe restricted to the relay user, or a mode 0600 Unix socket beside the database with
peer user checks. For long Unix paths the socket falls back to `/tmp` which must then be shared. Both processes must share the local IPC namespace. There is no HTTP metrics
route. A stopped or inaccessible relay returns exit code 1. Status reads no account rows and keeps
no snapshots.

The listener and public address describe this relay. Byte joins, packet associations, pending packet
requests, recovering legs and WebSocket legs are current counts. A recovering leg keeps its place
but has no usable carrier. Recoveries, forwarded bytes by sender,
completed joins by outcome and refusals accumulate since startup.
Log slots cover reservations and queued lines. JSON also includes capacity limits, peak counts,
proof verification, UDP datagrams shed at the receive limit or while busy, and queue timings under `pressure`. Counters can change during a read.
Under `udp`, `endpoint` is the actual bind and `advertised` is the configured public
destination. `validation` distinguishes disabled, per-leg and degraded operation.
After a listener failure check the bind and network, then restart to restore UDP.
WebSocket remains available. `last_data_from` counts associations whose last data
arrived by UDP on each leg. Echoes do not count. Quiet legs can retain an old observation. The listener accepts both
byte and packet joins. The relay cannot tell whether a quiet association
is a validated backup or whether an end-to-end path works.

## The connection log

**Upgrade change.** Existing configurations now default to `connection_log = "anonymous"`.
If your audit tooling requires attribution, explicitly set `connection_log = "identified"`
or pass `--connection-log identified` to `run`. Check your log parser before upgrading.

Each completed join, even an idle one, produces one JSON line on standard output.

```json
{"event":"joined_connection","start":"2026-10-04T09:30:00.000Z","end":"2026-10-04T09:30:01.345Z","duration_ms":1345,"kind":"byte","outcome":"closed","joining":{"carrier":"websocket","carrier_changes":0,"bytes_sent":1832},"serving":{"carrier":"websocket","carrier_changes":0,"bytes_sent":90211}}
```

Times are UTC and duration uses a monotonic clock. Counts cover whole frames passed on from each
side. Byte and packet joins share the summary. Each leg reports its last carrier and a count of
changes, including loss and recovery. Outcomes distinguish closure, access cuts, interruption,
transport errors, protocol errors, send timeouts and recovery expiry.

Identified mode adds the previous account fields (id, provider, subject and username) and each
server's fingerprint, hostname and initial WebSocket source address. Only a proxy named in
[`trusted_proxies`](configuration.md#trusted_proxies) can supply the original address.
Audit strings are limited to 512 UTF-8 bytes each. Neither mode records candidates, reflected
addresses, credentials or what a join carried.

Even anonymous timing, volume and carrier changes can correlate activity with proxy logs and other
observations. Limit access and set retention and rotation for both output streams, including
journals, container logs and exported copies. Diagnostics go to standard error (`RUST_LOG` defaults
to `info`). The account database stores neither live state nor connection history.

Whatever reads standard output must keep up. If it stops taking lines in, the Relay goes on carrying the connections
it has but refuses new joins once the log has fallen far behind, until it catches up. If writing to standard output
fails outright — a closed pipe, a full disk — the Relay says so on standard error, writes the lines it owes there,
and joins nothing more until it is restarted.

## Caps

Each Account may have at most 64 Servers logged in (`logins_per_account`) and 256 connections joined at once
(`joined_connections_per_account`), so no one Account can exhaust the Relay. A Server keeping a Remote in view
through the Relay holds one joined connection. Past a cap, a login or a join is refused, and Shaman tells its user
which cap was reached, to ask you to raise it or to remove a Login. Raise either in the configuration. Raising
`logins_per_account` far enough has the list of [an Account's machines](#finding-your-machines) cut short, since it
stays within one message of the protocol, which says so to its user: at the default cap it is always whole, and it
holds about 150 Servers however their hostnames are spelled, those waiting to be reached kept ahead of the rest.

Anyone who can reach the Relay can open a connection to it and prove a key made up on the spot, admitted or not, so
connections are capped as well, whoever opens them:

- the Relay holds at most 8,192 connections at once, from everyone together (`connections_at_once`), letting any
  past that go as it comes — before its TLS handshake, where it serves HTTPS — without disturbing what it holds,
  and saying so once on standard error. Keep it below the number of files the Relay's user may have open;
- at most 128 logins are under way at once (`logins_at_once`), and each Server logs in on one connection at a time;
- each Server may hold at most 32 idle connections — neither waiting to be reached, nor joined, nor logging in —
  where its Login stands (`idle_connections_per_server`), and 4 where it holds none
  (`idle_connections_per_server_without_login`), each of the latter let go once it has asked nothing for 30
  seconds.

A connection counts as idle only once it has gone five seconds asking nothing. A Server asks for a join, or takes
one up, the moment it has proven its key, so however many Remotes it reaches through the Relay at once none of
those connections is counted; what counts is the one connection a Server keeps to hear at once that its Login
stops standing, and any that proves and then sits. Asking for the list of an Account's machines is the same, on a
connection let go of once it is answered. Either idle cap may be as low as 1. [The configuration reference](configuration.md#connections_at_once-logins_at_once-idle_connections_per_server-idle_connections_per_server_without_login)
says what each counts.

## Requiring a fresh login

A Login stands until it is removed, so an unattended machine stays reachable for months. To require each Account to
log in afresh every so many days, set `fresh_login_days`: an Account not logged in as for longer lapses until one of
its Servers logs in again, which restores every Login under it.

## Keeping the GitHub App working

- **Keep the installation active.** An organization owner who suspends or uninstalls the app, or declines a change
  to its permissions, leaves the Relay unable to check that organization's members. While running, the Relay keeps
  its Accounts and refuses new logins it cannot check, saying why on standard error; as it next starts, it refuses
  to start, saying which organization and why — such as *the app's installation on it is suspended; an owner of the
  organization must unsuspend it*, or *this Relay's GitHub App is not installed on it*.
- **Adding the Members permission to an app already installed** makes GitHub ask each organization owner to accept
  it; until they do, the Relay refuses to start naming that organization. Give the app Members: Read-only from the
  start.
- **Device Flow** must stay enabled, and the client ID and private key the Relay is given must be the same app's.
  GitHub refusing the app's credentials is said on standard error, naming those and the machine's clock as the
  likely causes.
- **Rotating the private key**: generate a new one, give the Relay its path, restart it, then delete the old one at
  GitHub.

## Backups

The database holds every Account, every Login, and the GitHub IDs the admission rules' names were bound to; nothing
else needs keeping but the configuration file and the app's private key. Losing it means every user logging in
again. SQLite keeps it in write-ahead mode, in the database file and a `-wal` file beside it, so copy it whole:

- stop the Relay and copy the database file, with the `-wal` file beside it if there is one; or
- while it runs, with SQLite's own tool, as the Relay's user:
  `sudo -u shaman-relay sqlite3 /var/lib/shaman-relay/shaman-relay.db ".backup '/var/lib/shaman-relay/backup.db'"`, and
  then move the copy wherever backups go.

To restore, stop the Relay, put the copy in the database's place — removing any `-wal` and `-shm` files there — and
start it. The `.lock` file needs no backing up.

## When its records cannot be written

Should the database become unwritable while the Relay runs — a full disk, say, or another process holding it longer
than SQLite waits — a login, a join, or a Server's proof that needs what the Relay cannot read or record is
refused, and the Relay says why on standard error. A login so refused tells its user that the Relay could not use
its records; a Server whose proof is refused reads the Relay as Unreachable in `/relay`, and one whose join is
refused reads its Remote as Unreachable, each trying again on its own.

What the admission rules or `fresh_login_days` call for is never put off for it. An Account found to lapse — its
user out of the organization, or not logged in as for too long — lapses at once all the same: the Relay refuses its
Logins, cuts every connection that stood on them, and says on standard error that it could not record the lapse.
It then tries again to record it every 10 seconds, saying so each time it still cannot, and once it can, that it
has. Until then `accounts list` shows the Account as standing, though the Relay refuses it. One fresh login from any
of the Account's Servers, once the rules admit it, restores it either way.

A Relay that is stopped tries once more to record each lapse it has yet to. One it still cannot is lost with it, so as
it next starts it checks the Account again, and while the rules cannot tell about it, refuses its Servers as
unavailable for now until they can, as [Writing the admission rules](#writing-the-admission-rules) says. A Relay
that cannot record a lapse its rules call for as it starts refuses to start, saying why, rather than serve an
Account its records would still say stands.

## Versions and upgrades

The Relay carries a version of its own, apart from Shaman's, and is released only when it changes: a Shaman release is
not a Relay release you need to install. Once released, a Relay is held to a compatibility promise: a newer Shaman
works with an older Relay and an upgraded Relay with an older Shaman, so upgrading the Relay needs no coordinating
with its users' Shaman installs, nor theirs with you. A build whose `--version` says it speaks an `unstable-` Relay
protocol is from before that promise: until version 1 of the protocol is frozen, a Relay and a Shaman must speak the
same unstable version, which builds from around the same time of the repository do. A Server and a Relay that speak
different versions are refused, and `/relay` says which side is behind and must be upgraded.

Upgrade in place: stop the Relay, replace the binary or the image, and start the new one's `run` on the same
configuration and database. As it starts, it carries the database forward to its own version, keeping every Account,
Login and name binding, so nobody logs in again. Servers reconnect on their own. Start the new `run` before using
the new version's operator commands, which refuse records an older Relay left until a newer one has carried them
forward; never point a newer command line at the records of an older Relay still running. A database a newer Relay
has carried forward is refused by an older one, so take a backup before upgrading if you might go back. The new
Relay carries the database forward before it looks up the names in its admission rules, so a start refused there —
GitHub not answering as it checks an organization, say — has carried it forward already, and the older Relay will
not start on it again.

### Upgrading from `unstable-2` to `unstable-3`

Schedule one maintenance window for the relay, every server and the iPhone app.
Restarting the relay interrupts existing joins. A mismatch in either direction stops **all**
relay access, including HTTP/2 byte joins. Permitted direct TCP and direct QUIC paths still work.

1. Back up the database and configuration. Check that the public HTTPS endpoint and any
   TLS terminator meet the [proxy requirements](#behind-a-reverse-proxy). Allow long-lived
   WebSockets. No UDP port or HTTP/3 support at the proxy is needed.
2. Upgrade **the relay first**, including every shard. Use the existing configuration and
   database. Check `shaman-relay --version` for `Relay protocol unstable-3` and check
   `shaman-relay status`. Review log collection because the default is now anonymous.
3. Upgrade all servers and phones. Keep their identity and pairing files. Accounts, provider
   links, policy, pins, logins and removals carry forward. No new login or pairing is required.
   If a machine cannot connect, update the side named by Shaman. Never roll back to stale
   trust data, which can undo a removal.
4. Check that existing machines are listed, serving machines reconnect and existing peers
   can read live work. Watch capacity during reconnection. An idle backup uses a join slot.

The [release notes](../release-notes/relay-unstable-3.md) cover transport behaviour.
The earlier [legacy identity migration](../release-notes/post-quantum-identities-pairing.md)
applies only to installations predating `unstable-2`. The stable freeze remains separate.

## Using the Relay from Shaman

Give your users the relay's public address. In Shaman, each of them logs in to it from every server they want to reach,
or reach others from, and then makes the servers they want reachable serve through it. That server issues a `shaman-v2-`
invite, and the other machine or phone pairs by pasting the invite or scanning its terminal QR code (or, when both
attended servers explicitly opt in to the Experimental `interactive_pairing` setting, by experimental two-code
interactive pairing over a shared relay). All of it can be done in `/serve` as you go, and with no one at a screen
[from the command line](#from-the-command-line).

### Logging in

1. Run `/relay` to open the list of the Server's Relays.
2. Press `a`, type the address — exactly the public address — and press Enter.
3. Choose the Relay, which reads **Login needed**, and press Enter to log in. Shaman shows an address and a code,
   each of which `a` and `c` copy; visit the address on any device, enter the code, and authorize the app.

The Relay then reads **Logged in as** the GitHub user. Each Server logs in on its own, and stays logged in until its
user removes the Relay (`x`) or you remove its Login. A user the rules do not admit is told so, and that only the
Relay's operator can change it.

Logging in opens nothing: it makes no Server reachable, and nobody can reach it through the Relay for it.

`/serve` does this where you stand: `a` adds a Relay there, and Space on a row needing a login logs in. To stand under
another Account, press Enter on the Relay's row in `/relay` whose Login stands, which logs in again.

### Serving through the Relay

To make a Server reachable through the Relay, choose the Relay in its `/relay` list and press `s`, or press Space on
its row in `/serve`. Serving through a Relay is chosen for each Relay, and is off until chosen. The Server waits at the
Relay only while it is logged in there and Serving is on, so the Relay's row says what it waits on: **Serving
through**, or **Serves through once logged in**, or **Serves through once Serving is on** — issuing an Invite from
`/serve` turns Serving on, as does `shaman serve invite`. Press `s` again to stop.

A Server waits at the Relay only while it runs, and nothing starts one after a reboot unless
[a Login start](#starting-a-server-at-login) does.

### Issuing an Invite

On the Server to be reached, `/serve`, or `/peers`, opens on whether it Serves, the peers paired with it and the
Invite that stands, and changes none of them: see [the peers paired with a Server](#the-peers-paired-with-a-server).
`i` there begins an Invite. Where Serving is off this turns it on, which lets in the peers already paired, and the
view and the list say so. It then lists the ways the Invite may offer: this machine's own addresses, while its Serving
listener listens where another machine could reach it, and `Relay <address>` for each Relay the Server holds. A
listener bound to loopback offers none, and `/serve` says so. Each one an Invite can offer is ticked, and offered,
unless you leave it out with Space. Enter issues the Invite, offering exactly the ways ticked: leave the addresses out
for an Invite reached only through the Relay, or leave both kinds in, and the other machine reaches the Server
directly where it can and through the Relay where it cannot. Esc goes back, leaving Serving on.

Beneath the ways is what whoever redeems it may do here, **Operate · routine** unless you change it: `g` opens the
editor a peer's access is changed in, and Enter there keeps what you chose for this Invite.

Every invite is a single one-use `shaman-v2-` string carrying the serving server's full fingerprint, a random 32-byte
token, its suggested hostname, and the offered ways (`Ctrl+C` copies it). The old SPAKE2 short-code exchange (ADR-0065) has
been retired. An invite expires after ten minutes, is replaced by the next invite, and ends once spent or when the
server restarts.

When both attended servers sharing a relay explicitly opt in to the Experimental `interactive_pairing` setting (off by
default, read-only to sidekicks, awaiting independent cryptographic review), `/serve` (or interactive `shaman serve
pair`) can also open one explicit two-code interactive verification attempt over an isolated `shaman-interactive/1`
mutual TLS channel to deliver that invite to `/pair` on the other machine (ADR-0118). A failed interactive attempt
alone leaves the underlying invite usable until it expires, is replaced, or is spent.

Reopening `/serve` shows the invite you issued there while it stands. One issued from elsewhere is said to stand and
not shown, since issuing another replaces it.

For a phone, `q` draws the invite as a compact QR code in place of the overlay, for the Shaman app to scan, and `q` or
Esc goes back. The code holds the `shaman-v2-` invite itself and nothing else, and is drawn only when asked: in
half-blocks at the lowest error-correction level (`L`), with a margin of two light modules, dark on light whatever the
theme, sized to fit a standard 80 × 24 terminal for typical LAN + relay invites (showing the required terminal size and
copy fallback when too small, or copy-only above QR capacity). Once the invite is redeemed the code closes on the
overlay, which says which peer paired and lists it. Ended any other way, the code is taken down and the view says why.

The invite on screen can end from elsewhere: `shaman serve invite` or another Shaman attached to this server replaces
it, someone redeems it, it runs out, every peer is removed at once, or serving stops. `/serve` then says it no longer
works, and why, in its place. It is no longer shown, copy copies nothing, and `i` issues another.

A Relay an Invite cannot offer is marked `[-]` and says why, and Space on its row puts that right where you stand:

- **login needed**: Space begins the login, showing the address to visit and the code to enter, which `a` and `c` copy.
  Esc steps back and leaves the login under way; its row then says where the login stands, Space shows it again, and
  `/relay` finds the same login. A login the Relay refuses says why on the row.
- **not Served through**: Space Serves through that Relay. Its row says beforehand what that does: it makes this machine
  reachable through that Relay. A terminal too small to show all of that says so instead, and Space then does nothing.
  A login never turns this on, so a Relay needing both takes one key press for the login and another for this. Where
  the Server refuses, it says why on the row.

Once the Relay can be offered it is ticked like any other, and the next Invite offers it without reopening `/serve`;
this holds even for a Relay you had left out, since pressing the key on its row says you want it. `a` adds a Relay
here, with the same address entry as `/relay`, so a first-time setup can begin in `/serve`, which says so where the
Server holds no Relay. `/relay` does all of this too, and is where a Relay is removed or stops being Served through.

### The peers paired with a Server

`/serve` lists each peer by the name it gave itself, with whether it is connected or when it was last seen, what it
may do here, enough of its key's fingerprint to tell it by, and when it paired. The list follows them as they come, go
and change. One whose Shaman is too old to be let in says to update it there.

- **Enter**, or `e`, opens what the peer may do: a whole choice at once (**Observe**, **Operate**, **Full**, or
  **Paused**, which lets it do nothing and keeps it paired), each thing it may do on its own, and how far an Agent may
  run on its own for it, each as [below](#what-a-peer-may-do). ←→ and Space change the row you are on. Enter saves it
  all as one change, which takes effect at once, and Esc leaves the peer as it was. Where saving stops or holds back
  what the peer's Agents have running here, it says so first.
- `x` ends that peer's Pairing, and `X` every peer's. Each says what it does and waits for the same key again; any other
  key puts it down.

### Finding your machines

`/pair` opens on the other machines logged in under your Account at each Relay this Server holds, grouped by Relay:

```
On relay.example.com
› workstation   Serving
  build-box     Remote already
  old-laptop    not Serving (run /serve there)
```

- **Serving**: waiting at the relay right now. When `interactive_pairing` is enabled on both servers, Enter starts
  experimental two-code interactive pairing over that relay; otherwise paste a `shaman-v2-` invite in the invite field
  (see [Pairing through the Relay](#pairing-through-the-relay)).
- **not Serving**: logged in but not waiting, which may mean serving is off, it does not serve through this relay, or
  the machine is simply off. It cannot be chosen to pair, and Enter says what to do: put that right on it, then `Ctrl+R`
  here to refresh.
- **Remote already**: its key matches a Pairing this Server holds, and it is shown by the Remote's name. Enter says
  so.

A machine listed by two Relays is one row. It reads **Serving** if it waits at either, sits in the group of the first
it waits at or, waiting at neither, the first that lists it, and names the other; where the two were told different
hostnames, it goes by the one its group's Relay was told, and the selected row's detail says the other. Rows sharing a
name show the first characters of each fingerprint, and the selected row shows its whole fingerprint.

Each Relay is asked on its own as `/pair` opens, and its group fills in as it answers: **looking…** until then,
**Unreachable** if it does not answer within the Server's budget for that, **login needed** if the Server's Login
there does not stand, and **no other machines** if there are none. `Ctrl+R` asks them all again. Nothing is asked
except when a Client asks.

The Invite field stands beside the list throughout: pasting or typing an Invite puts it there wherever the keys are,
and `Tab` moves to it. Where nothing is found, it comes first, as it does for a Relay too old to list machines, which
says so in its group and goes on pairing by Invite as ever. A Server holding no Relay says beneath it what adding one would
give.

**None of this is believed.** A hostname is whatever the other Server said and a key is the Relay's word, and nothing
listed changes what this Server holds of any key. A Relay that lies can mislabel a row, and fail an attempt, and no
more: choosing a row forms no Pairing, and a Pairing is formed only as it always is, by redeeming an Invite and trusting
its preview. The Relay stores nothing to answer this, keeps no last-seen time, and writes nothing of it to either log.

### Pairing through the Relay

On the other machine, `/pair` takes a `shaman-v2-` invite by pasting it into the invite field (or scanning its terminal
QR code on iPhone). Every pairing connection uses fresh mutual TLS 1.3 with `X25519MLKEM768` alone and verifies both
complete post-quantum identities.

When both attended servers sharing a relay explicitly opt in to the Experimental `interactive_pairing` setting (off by
default pending independent cryptographic review), `/pair` can also select a serving machine listed by that relay to
run experimental two-code interactive pairing (`shaman-interactive/1`, ADR-0118). Each screen displays one 8-character
verification code and checks the other locally over an isolated mutual TLS channel before the serving machine releases
the `shaman-v2-` invite. A wrong well-formed code, cancellation, disconnect, timeout, or turning `interactive_pairing`
off immediately ends the attempt, clears both screens and secrets, and leaves the invite usable if reopened. Delivery
alone grants nothing: the receiving machine still validates the serving pin and selected relay inside the invite and
shows the ordinary preview and confirmation before fresh enrolment.

Either way, before anything is trusted, Shaman shows the serving server's
full fingerprint and, under **Reached by**, every way the invite offers: each relay whole, saying how this server stands
there — **logged in**, **login needed** or **Unreachable**. Enter trusts it, opening **Configure Remote**, where you
name the remote and may reorder the ways it is reached by; another Enter pairs. Esc at either step pairs nothing.

Pairing tries the direct ways the Invite offers first, and its Relays only once no direct way has answered within a
moment, so it needs a Relay only where no direct way answers. Where it needs one this Server has yet to log in at, it
logs in there first: Shaman adds the Relay to this Server where it holds no entry for it, shows the login's address and
code, and carries on pairing once the login is done — one login, and one paste. An Invite offering both kinds that
pairs directly — on the same network, say — neither adds the Relay it also offers nor logs in there, so reaching the
Remote through it from elsewhere later needs that Relay added and logged in at in `/relay` first. A Relay joins only
Servers logged in under the same Account, so both Servers must be logged in there as the same GitHub user; where they
are not, Shaman says so, and to log in as that user, by Enter on its row in `/relay`, or pair the two directly.

A Pairing is one-way, so **Configure Remote** also offers *Also let* the Remote *reach this machine*, off by default, for
two machines that should reach each other: it asks that other machine's user to pair back in one step. Off, you have the
one-way Pairing you asked for, and nothing is sent. It says why where it cannot be offered, since this machine must have
a way to offer: Serving on and its listener listening, or a Relay it Serves through. Its row puts that right, a choice
of its own as in `/serve`, and says first what Serving through a Relay opens.

The offer is a record on both machines and no Invite, and carries no token, so it lasts however long the answer takes,
across restarts of either. On the other machine a Notice is raised once, to the first Client that can show it, and the
offer stands in `/connect` until answered: Enter names the Remote and accepts it, and `x` twice declines. Nothing is
added there on its own. Since a Pairing is one-way, that machine cannot call this one with its answer, so this machine
acts on it when it next connects, which takes someone on this machine opening `/connect` or looking at that Remote;
until then `/connect` there says it is waiting on that. Then this machine issues an Invite for that machine's key alone,
shown nowhere and offering every way it has, rather than those `/serve` would let you pick, which leaves any Invite you
issued from `/serve` good and is left good by one issued later, and that machine redeems it at once through whichever way
answers, Relays it logged in at among them. Where this machine has no way to offer by then, it issues nothing, the
offer stands, and both say why; once it has one the rest takes no further step. Where the redemption fails, that
machine says why and it is tried again from time to time while the two are connected. The result is an ordinary second
Pairing: each is ended on its own.

`/connect` shows the offer with its Remote, and `w` withdraws it, which reaches the other machine when this one next
connects; nothing is issued for it from then on. Ending the Pairing from either side ends the offer. See
[ADR-0066](../adr/0066-offer-to-pair-back-by-a-standing-record-and-a-token-bound-to-one-key.md).

### Reaching a Remote

Shaman reaches a paired Remote directly where it can, and through a Relay where it cannot, trying the direct ways first.
`/connect` lists the Remotes, and the one chosen lists the **Relays it Serves through**, saying how this Server
stands at each — **logged in**, **login needed**, **Unreachable**, or **not added here, so not used**. A Relay this
Server holds no entry for is never used to reach the Remote until it is added in `/relay` and logged in at.

### When a Login stops standing

Should a Login come to be refused — its Account lapsed, or you removed it — Shaman raises a Notice once, *Login needed
at* the Relay's address, pointing to `/relay` to log in, and the Relay reads **Login needed** there, where Enter logs
in again, as Space does on its row in `/serve`. A Remote that nothing but that Relay reaches reads Unreachable, offering *Log in to try again*, which leads
to the same login. Where the Account lapsed, one fresh login from any of its Servers restores every Login under it. A
Relay that has merely stopped answering reads Unreachable instead, and Shaman keeps trying it on its own.

A Relay that has just started and cannot yet tell whether its rules still admit an Account — GitHub not answering
for its membership — reads Unreachable as well to that Account's Servers, saying it could not tell as it started,
and raises no Notice and asks for no login: Shaman tries it again on its own, and it stands again, or reads **Login
needed**, once GitHub says.

### Serving with no port open

A Server Serving through a Relay needs no listening port at all. The **Serving listener** setting, in the
Remote access tab of the settings panel (`/settings`), is on unless turned off: off, the Server binds no port while it
Serves, and is reached only through the Relays it Serves through, and `/serve` offers none of the machine's own
addresses.

### Starting a Server at login

To have a Server come back with nobody at the machine, run `shaman server install` there, which sets up a Login start: this
Channel's Server starts whenever you log in, with no elevation. `shaman server status` says whether one is set up, reading
only what install wrote, so it cannot see one turned off in the service manager itself: a Login Items toggle,
`launchctl disable`, a disabled Task or a masked unit. `shaman server uninstall` removes it. Neither touches a Server running
now: it comes into force at the next login, and `shaman server start` starts one before then.

From then on a Server that crashes is restarted, within about ten seconds. One stopped by `shaman server stop` stays stopped
until the next login or `shaman server start`, or until something starts one as a Client does: opening Shaman, or running a
[`shaman relay` or `shaman serve` command](#from-the-command-line). That holds for a stop issued just after a crash, when
there is nothing to stop and `shaman server stop` says so. A plain `kill` is taken as a stop too; only something like `kill -9` reads as a
crash. A Server that hangs is neither restarted nor stoppable this way: `shaman server stop` reports it unreachable.

Whatever starts a Server chooses its Config Document, and the Keeper leaves one that is running be. So a command run after
`shaman server stop` under another `SHAMAN_CONFIG_DIR` or `XDG_CONFIG_HOME` has a Server running on that document, pins and all,
that the Login start then adopts until it next stops. Run such commands with the environment you installed from.

Install again after moving Shaman or changing your `PATH`, since a Server started this way finds its Providers on the `PATH`
kept when you installed. Install warns of a binary path that may not survive an upgrade, of `PATH` entries a reboot takes
away, and of variables it will not carry because they may hold secrets or belong to that shell: API keys, tokens, proxy
settings and a Provider's own settings. It names them and never keeps their values, so a Provider or Relay relying on one
needs another way in.

What each platform covers:

- **macOS**: a LaunchAgent, run by a login at the Mac's screen. A Mac waits for its login keychain, which holds the
  Server's identity key, so one that has rebooted and that nobody has logged in to, or that is reached only over SSH,
  stays Unreachable. A Server started this way may count as its own program to macOS's privacy checks, so work in
  Documents, Desktop or Downloads may raise a consent prompt that waits for someone at the screen. That, and what a
  logout does to it, have not been verified.
- **Linux**: a systemd user unit, run from the user's first login. At the last logout the Server is ended outright, as a
  crash would, and the next login starts another. To run with no session at all, run `loginctl enable-linger $USER`; a
  key kept in a keyring nothing has unlocked then fails Serving where you can see it. A machine with no systemd user
  instance, such as a container, is told so, and has whatever starts things there run `shaman server start`.
- **Windows**: a Scheduled Task at this user's logon. A machine that nobody has logged on to stays Unreachable. The Task's
  name holds the machine's, so after renaming the machine `shaman server status` and `uninstall` no longer find it: delete
  the old `shaman-server-…` Task in Task Scheduler, and install again.

A Server that cannot read its identity key never makes a new one: it goes on serving its own machine, and fails Serving
where you can see it until the store answers.

### Pinning a Relay in a Config Document

So that nobody types the address on each machine, your dotfiles or your company's rollout can pin it in Shaman's Config
Document: `shaman.jsonc` in `~/.config/shaman/`, on every platform (`$XDG_CONFIG_HOME/shaman/` or `$SHAMAN_CONFIG_DIR` where
those are set). Pinned Settings live side by side in that one document, so a rollout merges this in rather than
replacing the file.

```jsonc
{
  // The Relay every machine here is to hold an entry for.
  "serving": {
    "relays": ["https://relay.example.com"],
  },
}
```

Each address appears in `/relay` marked **pinned**, reading **Login needed**, with nothing typed on that machine. The
list is also on the Remote access tab of `/settings`, which edits the same Config Document.

A pinned address is an entry and that is all. It logs in to nothing and opens nothing, and it sends the Relay no traffic
at all until a user logs in there. Each machine's Login is still formed by its own user, as under
[Logging in](#logging-in), and Serving through the Relay is still chosen on each machine and off until chosen. So a
rollout to a thousand machines costs the Relay nothing, and admits nobody the admission rules do not.

A running Server follows a change to this list within a couple of seconds, with no restart. That goes for this list
alone, since a pin opens nothing: anything else changed in the file takes effect at the next start, and until then Shaman
names each key that differs, in a Notice and in `/settings`. An address written two ways (`relay.example.com` and
`https://RELAY.example.com/`) is one entry, though a host name's trailing dot makes it another address, and an entry a
user already holds is pinned as it stands, keeping its Login and its choice to Serve through it. An address no Relay is
reached at is ignored alone, saying which entry of the list it was, and the others still apply. Deleting the document
unpins its addresses, and one that stops parsing while a Server runs says so and takes nothing away until it is mended.

`x` on a pinned Relay is refused, saying which Config Document pins it, since it would only come back. Taking an address
out of the document, or out of the list in `/settings`, unpins it and leaves the entry, and any Login there, standing,
because removing a Relay also has the Relay forget the Login, which a config edit should not do on its own. Its user removes the entry when they want it
gone.

### From the command line

A machine with no one at its screen, a container or a provisioning script drives the same Server with commands, which
do what `/relay` and `/serve` do and differ only in how they say it:

```
shaman relay list [--json]
shaman relay add <address>
shaman relay login <address> [--identity hardware|hybrid|software]
shaman relay serve-through <address> on|off
shaman relay remove <address>
shaman serve invite [--no-addresses] [--no-relays] [--relay <address>]... [--json]
                    [--preset observe|operate|full | --capability <cap>...]
                    [--posture-ceiling ask|routine|contained|unrestricted]
                    [--identity hardware|hybrid|software]
shaman serve pair [--no-addresses] [--relay <address>]...
                  [--preset observe|operate|full | --capability <cap>...]
                  [--posture-ceiling ask|routine|contained|unrestricted]
                  [--identity hardware|hybrid|software]
shaman serve peers [--json]
shaman serve peers list [--json]
shaman serve peers remove <peer>
shaman serve peers remove --all --yes
shaman serve peers update <peer> [--preset observe|operate|full | --capability <cap>... | --clear-capabilities]
                    [--add-capability <cap>...] [--remove-capability <cap>...]
                    [--posture-ceiling ask|routine|contained|unrestricted] [--json]
```

A headless set-up, from nothing to an issued Invite:

```sh
shaman relay add https://relay.example.com
shaman relay login https://relay.example.com
#   Visit https://github.com/login/device and enter the code WDJB-MJHT
#   ... someone does, on any device, and the command ends
shaman relay serve-through https://relay.example.com on
INVITE=$(shaman serve invite --no-addresses)
```

The Invite is redeemed in `/pair` on the other machine. Redeeming from the command line is left out on purpose: it
involves a trust decision the preview exists for.

Each command runs against this Channel's Server, chosen as Shaman itself chooses it (`SHAMAN_CHANNEL` and the state
directory), with the same token, so it works for the same user and nobody else. Where none runs, it starts one as a
Client would and says so on standard error, even one stopped by `shaman server stop`: a stop holds a Keeper back, not a
person running a command. A command from a build other than the running Server's replaces that Server, as any Client
does, so keep to one install. `SHAMAN_CONFIG_DIR` matters only where a command starts a Server.

**What goes where.** What was asked for goes to standard output, and only that: the listing, the Invite, the peer as it
was changed, or the line saying where to log in. Everything else goes to standard error, including that Serving was
turned on, what serving through a relay does, and why something was left out. Nothing carries colour.

- **`relay add`** writes the address the one way a Relay's is written, as `/relay` does. Adding one held already, or
  pinned, is success, because running a script twice is normal.
- **`relay login`** prints `Visit <address> and enter the code <code>` as one line, so `| head -1` has both, and stays
  until the login ends. A login already under way, begun by anyone, is followed rather than begun again, and a Login that
  stands is said to and exits at once; to stand under another Account, `relay remove` and start again, or press Enter on its
  row in `/relay`. The login is the Server's: interrupting the command, or losing whatever read its
  output, leaves it under way, where `relay login` and `/relay` find it. It ends with its Server.
- **`relay serve-through on`** makes this machine reachable through that Relay, and says so, and what it still waits on:
  as in `/relay`, the choice is remembered ahead of a login or of Serving being on, and turns neither on. **`off`** stops
  waiting there and leaves the Login.
- **`relay remove`** forgets the Login at the Relay as well, and does not ask. A Relay a Config Document pins refuses, naming
  the document. Removing an address the Server does not hold is a failure, since a mistyped one would leave the machine logged
  in where the script took it to have left. One an earlier Shaman kept at a plain `http://` address elsewhere than this
  machine is removed without its Relay being told, since nothing is asked at such an address any longer: the command says
  so and succeeds.
- **`serve invite`** turns serving on as an invite from `/serve` does and says so, which writes `serving.enabled` to
  the config document as that does. It offers every way `/serve` would tick: this machine's own addresses and each
  relay it can offer, saying of each left out why. `--no-addresses` offers relays alone, `--no-relays` addresses
  alone, and `--relay <address>`, repeated, exactly the relays named, however each is written. Naming one the server
  cannot offer fails, saying why and turning nothing on; so does asking for nothing that could be offered, such as a
  listener bound to loopback with no relay to offer. A listener found unable to listen, its port taken say, is said,
  and the invite offers the relays all the same where there are any; where there are none it fails, with serving left
  on, as it says.
  What whoever redeems it may do here is said by `--preset` or `--capability`, and how far an agent may run on its own
  there by `--posture-ceiling`, as [below](#what-a-peer-may-do); it is `operate` and `routine` where neither says.
- **`serve pair`** guides an interactive terminal (locally or over authenticated SSH with a PTY) through experimental
  two-code interactive pairing over an offered shared relay when `interactive_pairing` is turned on locally; it refuses
  non-interactive execution cleanly without opening an attempt.
- **`serve peers`** lists this Server's **peers**, the Servers and phones that may reach it, and whether Serving is on:
  each by the name it goes by here, whether it is connected, what it may do, whether Shaman there is too old to be let
  in, when it paired and was last seen, and its key's fingerprint. `serve peers list` is the same. A peer is seen as it
  connects, asks anything, and goes. When one paired is not recorded for those paired before Shaman kept it.
- **`serve peers remove <peer>`** ends that peer's Pairing at once, and does not ask: what it holds open is cut, and
  what its Agents have running here is stopped and deleted. `--all --yes` ends every Pairing a peer has here the same
  way, all of them or none, and discards any invite that could still be redeemed, even where
  there is no peer; a Server with none is success, as running it twice is. Serving stays on. Without `--yes` it does
  nothing and exits 2. The Pairings this Server made the other way, to the machines it reaches, are left as they are,
  and so is an offer to pair back it made one of them: both are removed in `/connect`.
- **`serve peers update <peer>`** changes what a peer may do, at once and all together, with nothing to pair again. Only
  what is named changes: `--preset` sets what it may do and how far, `--capability` sets exactly what it may do,
  `--clear-capabilities` pauses it, and `--add-capability` and `--remove-capability` change what it holds by then,
  undoing no edit made meanwhile elsewhere, or, beside a `--preset`, what that gives in place of what it holds. The last
  two do not go with `--capability` or `--clear-capabilities`, and naming nothing to change exits 2.

**Which peer.** `<peer>` is a peer's name, in any case, or what its fingerprint begins with, at least 6 characters of
it. One that names no peer, or more than one, as where a peer is named what another's fingerprint begins with, exits 1
having changed nothing; where it names several they are listed on standard error, each with enough of its fingerprint to
name it alone. The whole of a fingerprint always names its peer.

An invite lasts ten minutes, is redeemed once, and **replaces any issued before it**, so running `serve invite` twice kills
the first, and an open `/serve` showing it says so. Standard output closed outright (`>&-`) cannot be told from
`> /dev/null`, so the command exits 0 having shown the invite to nobody, and has still replaced the last one; a pipe closed
by its reader does fail. An invite reaches no log and is never an argument.

#### What a peer may do

| Capability | What it allows a peer to do here |
| --- | --- |
| `sessions:read` | Read Sessions and follow them |
| `sessions:operate` | Begin, prompt, interrupt and change Sessions, and answer what they ask |
| `filesystem:read` | Browse this machine's directories |
| `usage:read` | Read usage metrics |
| `forge:read` | Read GitHub's issues, pull requests and checks as this machine is signed in |
| `forge:write` | Change GitHub as this machine is signed in: file, comment, review, merge, push and open pull requests |
| `agents:remote` | Have Agents there act here, and run Subagents here |

| Preset | Capabilities | Posture ceiling |
| --- | --- | --- |
| `observe` | `sessions:read` | `ask` |
| `operate` | all but `agents:remote` | `routine` |
| `full` | all of them | `unrestricted` |

A preset stands for these as it is named, and is stored as them, so a capability a later Shaman adds is held by no peer
until it is given. The **posture ceiling** is how far an Agent may run on its own at that peer's asking: `ask`,
`routine`, `contained` or `unrestricted`, the least first. `--capability`, `--add-capability` and `--remove-capability`
each take several, or may be repeated, so name the peer ahead of them.

#### Exit status

| Status | Meaning |
| --- | --- |
| 0 | It did as asked, or that already held |
| 1 | It could not, saying why on standard error |
| 2 | Its command line cannot be read, an address no relay could be at among that |
| 3 | `relay remove` removed the relay here, but the relay did not answer, so it may still hold a login for this server until its operator removes it |
| 4 | `relay login` was refused: by you at the identity provider, or by the relay, whose operator is the one to ask |
| 5 | `relay login` ended with no one refusing it: it expired or the relay stopped answering, and trying again may help |
| 6 | Creating a software-only server identity requires explicit local consent on this machine; standard error names the command |
| 130 | `relay login` was interrupted by Ctrl+C, which leaves the login under way |

SIGTERM and SIGHUP end a command by the signal, with no status of these, and leave a login under way at the server as well.

Status 1 covers a Server that could not be reached, a Relay that refused or could not be reached as a login began, and a
Server that stopped while `relay login` followed it. Removing a Relay never logged in at asks nothing of it and exits 0,
since it can have left nothing there.

#### JSON

`shaman relay list --json` prints one line:

```json
{
  "serving": true,
  "relays": [
    {
      "address": "https://relay.example.com",
      "state": "logged_in",
      "account": { "provider": "github", "username": "octocat" },
      "unreachable_reason": null,
      "serve_through": true,
      "login_under_way": false,
      "pinned_in": null
    }
  ]
}
```

`serving` says whether Serving is on, in force. `state` is `logged_in`, `login_needed` or `unreachable`. `account` is null
until the Relay has named one, `unreachable_reason` says why it reads `unreachable`, and `pinned_in` names the Config
Document pinning it. A login's code is never listed: `login_under_way` says there is one, and `relay login` shows it.

`shaman serve invite --json` prints one line, its secrets on standard output as the plain form's invite is:

```json
{
  "invite": "shaman-v2-...",
  "ways": [
    { "kind": "direct", "address": "192.0.2.8:7777" },
    { "kind": "relay", "address": "https://relay.example.com" }
  ],
  "capabilities": ["sessions:read", "sessions:operate", "filesystem:read", "usage:read"],
  "posture_ceiling": "routine"
}
```

`capabilities` and `posture_ceiling` are what whoever redeems it may do here, however that was asked for: no preset is
named.

`shaman serve peers --json`, and `shaman serve peers list --json`, prints one line:

```json
{
  "serving": true,
  "peers": [
    {
      "name": "laptop",
      "fingerprint": "3f9a6c0d52b84e71a9c3d8e06b17f4253f9a6c0d52b84e71a9c3d8e06b17f425",
      "connected": true,
      "behind": false,
      "capabilities": ["sessions:read", "sessions:operate", "filesystem:read", "usage:read"],
      "posture_ceiling": "routine",
      "paired_at": "2026-01-31T09:15:02.481Z",
      "last_seen_at": "2026-02-03T17:40:11.006Z"
    }
  ]
}
```

`behind` says Shaman there is too old to be let in until it is updated. An empty `capabilities` is a peer that is
paused. `paired_at` and `last_seen_at` are RFC 3339 moments in UTC, each null where it is not recorded. A peer that
is connected may also have `active_paths`, which lists each kind of path it is connected over and how many connections
it holds there.
`shaman serve peers update <peer> --json` prints one line too, the peer as it then is: an object as `peers` holds.

Fields may be added; those here keep their meanings. These shapes belong to the command line and do not follow the
Server's own API.

#### Agents

These commands are bound by what any process of your user can do, and an Agent's shell is one: it can read the same
token, so it could already issue an Invite by asking the Server directly, and now has one obvious command for it. An
Agent that runs `shaman serve invite` gets an Invite it can send anywhere, and whoever redeems it can run commands here;
with `shaman serve peers` it can let a peer do more, or end its Pairing. The Invite also lands in the Agent's Transcript
and goes to its Provider. Shaman's Tools withhold all this from a Sidekick, and that bound stops at the shell: what
stands in the way is the Provider's own gate on the command. Shaman cannot tell an Agent's shell from yours. ADR-0068
says what is known and what is not.

#### The server's identity key

Every pairing and relay login rests on this server's post-quantum identity key (ADR-0115, ADR-0116). `shaman server
status` says where it is kept and which algorithm it uses, asking no store or hardware anything (for example, `In the
Secure Enclave (ML-DSA-87)`, `Split between the TPM and …`, `In an owner-only file alone (ML-DSA-87)`, or `No identity
created yet`), showing a persistent protection warning only for software alone. These commands manage it against the
running server, or on its data directory where none runs, starting none:

```
shaman server identity [status [--json]]
shaman server identity allow-software system|file
shaman server identity revoke-software system|file
shaman server identity require-hardware
shaman server identity rotate [--identity hardware|hybrid|software] [--yes]
shaman server identity reset [--yes]
```

- **`status`** adds the key's full 64-hex fingerprint, its strategy and algorithm, the software tiers this machine
  allows for a new key, `SHAMAN_IDENTITY_STORE` where it is set (`system` or `file`, for software alone), whether the
  hardware could keep a key or stronger upgrade now, and how many peers, remotes and relay logins replacing it would end.
- **`allow-software`** lets this machine alone keep a new software-only ML-DSA-87 key in the platform credential store
  (`system`) or an owner-only file (`file`), warning on standard error of that tier's risk. It is kept in the data
  directory, never in a config document, so a synced `shaman.jsonc` never downgrades another machine.
  **`revoke-software`** revokes consent for one tier without affecting the other, and **`require-hardware`** revokes
  software consent altogether. None of them moves a key already kept.
- **`rotate`** replaces the key with a new verified identity (preferring the strongest usable hardware or hybrid option,
  or what `--identity` / `SHAMAN_IDENTITY_STORE` names); **`reset`** starts again with no key until one is next needed,
  as a key lost or refused for good needs. Both end every local pairing and relay login, keeping each relay's address
  and whether this machine serves through it, and leave local sessions running. Without `--yes` each says what it would
  end and exits 1, changing nothing. Run against a running server, `rotate` first tries best-effort parallel withdrawal
  and relay login removal under the old identity for at most two seconds; run offline on the data directory, `rotate`
  and `reset` contact nobody. No old identity can vouch for a replacement: after a suspected compromise or offline
  reset, remove surviving old peer records on remote machines (`shaman serve peers remove <peer>`) and surviving old
  logins on relays (`shaman-relay logins remove <fingerprint-prefix>`).

Where `serve invite`, `serve pair`, or `relay login` cannot use the key, it says why on standard error, what to do about
it, and, where software may keep the key or only a new identity puts it right, the exact `allow-software` or `reset
--yes` command, and exits nonzero (status `6` when an unattended run lacks software consent).
