#!/usr/bin/env python3
"""Isolated Linux packet lab. Run with unshare -Urn, Python 3.12, iproute2 and nftables.
All interfaces, routes, sysctls and rules live in anonymous, process-owned namespaces.
"""
import errno
import os
import select
import socket
import subprocess
import sys
import time
from enum import Enum
from pathlib import Path


def run(command, data=None):
    subprocess.run(command.split(), input=data, text=True, check=True)


def check(ok, what):
    if not ok:
        raise RuntimeError(what)


def namespace():
    os.unshare(os.CLONE_NEWNET)
    run("ip link set lo up")
    return os.open("/proc/self/ns/net", os.O_RDONLY)


def udp(address, port):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind((address, port))
    sock.settimeout(.3)
    sock.setsockopt(socket.IPPROTO_IP, 10, 2)  # Linux IP_MTU_DISCOVER = IP_PMTUDISC_DO (DF)
    return sock


def host(router, index):
    # Move one end into the private host namespace by file descriptor.
    os.setns(router)
    run(f"ip link add dev lan{index} type veth peer name edge")
    ns = namespace()
    os.setns(router)
    subprocess.run(["ip", "link", "set", "edge", "netns", f"/proc/self/fd/{ns}"],
                   pass_fds=(ns,), check=True)
    run(f"ip addr add 10.0.{index}.1/24 dev lan{index}")
    run(f"ip link set lan{index} up")
    os.setns(ns)
    os.close(ns)
    ip = f"10.0.{index}.2"
    run(f"ip addr add {ip}/24 dev edge")
    run("ip link set edge up")
    run(f"ip route add default via 10.0.{index}.1")
    return udp(ip, 4000), socket.socket()


def receive(sock):
    try:
        return sock.recvfrom(2048)
    except TimeoutError:
        return None, None


def frame(length):
    buf = bytearray()
    while len(buf) < length:
        part = os.read(0, length - len(buf))
        if not part:
            sys.exit()
        buf.extend(part)
    return buf


def fragmentation_failures():
    # Read the router namespace, not the client's cached path MTU.
    names, values = Path("/proc/net/snmp").read_text().splitlines()[:2]
    return int(values.split()[names.split().index("FragFails")])


def bridge(a, b, left, right, mtu):
    """Carry opaque test datagrams through the actual mappings in both directions."""
    peers = {a: (right, 0), b: (left, 1)}
    failed = fragmentation_failures() if mtu else None
    print("ready", flush=True)
    while True:
        readable, _, _ = select.select([a, b, 0], [], [])
        for src in readable:
            if src == 0:
                header = frame(3)
                packet = frame(int.from_bytes(header[1:], "big"))
                if header[0] == 0:
                    try:
                        a.sendto(packet, right)
                    except OSError as error:
                        # Subsequent sends can hit the cached PMTU locally.
                        if not mtu or error.errno != errno.EMSGSIZE:
                            raise
                    if (failed is not None and len(packet) + 28 > mtu
                            and fragmentation_failures() > failed):
                        # A separate control record, never delivered to either socket.
                        sys.stdout.buffer.write(b"\x02" + len(packet).to_bytes(2, "big"))
                        sys.stdout.buffer.flush()
                        failed = None
                else:
                    b.sendto(packet, left)
            else:
                packet, observed = src.recvfrom(65535)
                expected, index = peers[src]
                # Only the two reflected tuples have loopback aliases.
                if observed == expected:
                    sys.stdout.buffer.write(bytes([index]) + len(packet).to_bytes(2, "big") + packet)
                    sys.stdout.buffer.flush()


def read_packet():
    return frame(int.from_bytes(frame(2), "big"))


def write_packet(packet):
    sys.stdout.buffer.write(len(packet).to_bytes(2, "big") + packet)
    sys.stdout.buffer.flush()


class Mode(Enum):
    STANDALONE = None
    BRIDGE = "--bridge"
    REPORT = "--report"
    REFLECT = "--reflect"


def exchange(client, reflector, packet, blocked, answer):
    destination = reflector.getsockname()
    check(len(packet) == 1232, "full-size request")
    client.sendto(packet, destination)
    data, observed = receive(reflector)
    if blocked:
        check(data is None, "outbound UDP block")
        return None, b""
    check(data == packet, "request survived NAT")
    reply = answer(observed, data)
    reflector.sendto(reply, observed)
    check(receive(client) == (reply, destination), "full-size echo")
    return observed, reply


def report_observations(client, reflectors, blocked):
    for reflector in reflectors:
        destination = reflector.getsockname()
        observed, _ = exchange(client, reflector, bytes(1232), blocked, lambda _, data: data)
        result = f"{observed[0]}:{observed[1]}" if observed else "-"
        print(f"{destination[0]}:{destination[1]} {result}")


def reflect_checks(client, reflectors, blocked):
    # Keep both round trips of the authenticated size check on the same
    # tuple. Only the caller and the real relay interpret the datagrams.
    def answer(observed, data):
        write_packet(socket.inet_aton(observed[0]) + observed[1].to_bytes(2, "big") + data)
        return read_packet()

    print("ready", flush=True)
    for reflector in reflectors:
        for _ in range(2):
            observed, echo = exchange(client, reflector, read_packet(), blocked, answer)
            write_packet(echo)
            if observed is None:
                break


class GatewayTrial(Enum):
    # Every trial starts with the same restricted, destination-dependent
    # NAT on the serving side. These are the names accepted by --bridge.
    OFF = "mapping-filter+off"
    INBOUND = "mapping-filter+inbound"
    STABLE = "mapping-filter+stable"
    ONE_WAY = "one-way+stable"

    @property
    def port(self):
        return 6001 if self in (self.STABLE, self.ONE_WAY) else 7001

    def prepare(self, server, peer, stranger, public, other):
        # Only change this disposable namespace. No router discovery.
        if self != self.OFF:
            run("nft insert rule ip lab filter_in ip daddr 10.0.1.2 udp dport 4000 accept")
            stranger.sendto(b"inbound", (public, 6001))
            check(receive(server)[0] == b"inbound", "inbound forwarding")
        if self == self.INBOUND:
            # Conntrack cannot express two different source mappings for
            # the same internal flow. Forward the peer's inbound traffic
            # statelessly, leaving outbound source translation untouched.
            # The rewritten source must also pass reverse path filtering.
            run(f"ip route add {other}/32 dev lan2")
            run(f"nft insert rule ip lab ingress iifname lan2 ip saddr 10.0.2.2 "
                f"udp sport 4000 ip daddr {public} udp dport 6001 notrack "
                f"ip saddr set {other} udp sport set 6002 "
                "ip daddr set 10.0.1.2 udp dport set 4000 accept")
        if self.port == 6001:
            run(f"nft insert rule ip lab outbound ip saddr 10.0.1.2 udp sport 4000 snat to {public}:6001")
        # Observe both peer tuples before passing the sockets to Shaman.
        server.sendto(b"map", (other, 6002))
        check(receive(peer) == (b"map", (public, self.port)), "peer mapping")
        peer.sendto(b"peer", (public, 6001))
        expected = (None, None) if self == self.OFF else (b"peer", (other, 6002))
        check(receive(server) == expected, "peer inbound tuple")
        if self == self.ONE_WAY:
            run(f"nft insert rule ip lab ingress iifname lan1 ip daddr {other} udp dport 6002 drop")

    def verify(self, arrivals, origin, public, other):
        if self == self.OFF:
            check(origin is None, "peer traffic arrived without a lease")
        else:
            check(origin == (other, 6002), f"lease must forward the peer tuple, got {origin}")
        if self == self.ONE_WAY:
            check(not arrivals, "outbound traffic crossed the one-way block")
        else:
            check(arrivals and arrivals[0][1] == (public, self.port), "lease outbound tuple")
        return self == self.STABLE


def scenario(case, mode=Mode.STANDALONE):
    trial = GatewayTrial(case) if "+" in case else None
    name = "mapping-filter" if trial else case
    router = namespace()
    a, control = host(router, 1)
    reporting = mode in (Mode.REPORT, Mode.REFLECT)
    if not reporting:
        b, _ = host(router, 2)
    relay, listener = host(router, 3)
    alternate = udp("10.0.3.2", 4001)
    if not reporting:
        stranger = udp("10.0.3.2", 4002)
        listener.bind(("10.0.3.2", 5000))
        listener.listen()
    os.setns(router)
    os.close(router)
    Path("/proc/sys/net/ipv4/ip_forward").write_text("1")
    public = "192.0.2.1"
    other = public if name.startswith("hairpin") else "192.0.2.2"
    restricted = "filter" in name
    dependent = "mapping" in name
    # The first destination uses the reflected port. Dependent mapping
    # allocates another port for any other destination. The raw chain
    # models the inbound pinhole independently of conntrack's reverse NAT.
    rules = f"""
table ip lab {{
 chain ingress {{
  type filter hook prerouting priority raw; policy accept;
  iifname "lan2" ip daddr {public} udp dport 6001 {"drop" if name == "hairpin-off" else "accept"}
  iifname "lan1" ip daddr {other} udp dport 6002 {"drop" if name in ("hairpin-off", "one-way") else "accept"}
 }}
 chain inbound {{
  type nat hook prerouting priority dstnat; policy accept;
  ip daddr {public} udp dport 6001 dnat to 10.0.1.2:4000
  ip daddr {other} udp dport 6002 dnat to 10.0.2.2:4000
 }}
 chain outbound {{
  type nat hook postrouting priority srcnat; policy accept;
  ip saddr 10.0.1.2 udp dport 4000 ip daddr 10.0.3.2 snat to {public}:6001
  ip saddr 10.0.1.2 udp sport 4000 snat to {public}:{7001 if dependent else 6001}
  ip saddr 10.0.2.2 udp sport 4000 snat to {other}:6002
 }}
}}
"""
    if restricted:
        # Only admit return traffic from a destination contacted by A.
        rules = rules.replace("chain inbound", """
 chain filter_in {
  type filter hook forward priority filter; policy accept;
  ip daddr 10.0.1.2 udp dport 4000 ct state new drop
 }
 chain inbound""")
    if name == "expiry":
        Path("/proc/sys/net/netfilter/nf_conntrack_udp_timeout").write_text("1")
        rules = rules.replace(f"ip daddr {public} udp dport 6001 dnat to 10.0.1.2:4000", "")
    run("nft -f -", rules)
    if reporting:
        if name == "blocked":
            run("nft insert rule ip lab ingress ip saddr 10.0.1.2 udp sport 4000 drop")
        report = reflect_checks if mode == Mode.REFLECT else report_observations
        return report(a, (relay, alternate), name == "blocked")
    marker = bytes(1232)
    control.settimeout(1)
    listener.settimeout(1)
    control.connect(listener.getsockname())
    channel, _ = listener.accept()
    channel.settimeout(1)
    for sock, expected in [(a, (public, 6001)), (b, (other, 6002))]:
        sock.sendto(marker, relay.getsockname())
        data, observed = receive(relay)
        check((data, observed) == (marker, expected), "reflection")
    if name == "expiry":
        time.sleep(1.2)
    relay.sendto(marker, (public, 6001))
    check((receive(a)[0] == marker) == (name != "expiry"), "binding lifetime")
    stranger.sendto(b"unsolicited", (public, 6001))
    check((receive(a)[0] is None) == (restricted or name == "expiry"), "filter")
    a.sendto(marker, alternate.getsockname())
    check(receive(alternate)[1] == (public, 7001 if dependent else 6001), "mapping")
    if trial:
        check(restricted and dependent, "gateway trials must use the same NAT")
        trial.prepare(a, b, stranger, public, other)
    if name == "rebind":
        # Use a new external port and retire the old port before the next probe.
        run(f"nft insert rule ip lab outbound ip saddr 10.0.1.2 udp sport 4000 snat to {public}:7002")
        run("nft insert rule ip lab ingress udp dport 6001 drop")
    mtu = {"mtu": 1220, "relay-mtu": 1250}.get(name)
    if mtu:
        run(f"ip route add 10.0.2.2/32 dev lan2 mtu {mtu}")
        # Keep the smaller direction usable for short probes. The relay
        # case admits an inner QUIC packet but not its 32-byte envelope.
        small = bytes(1200 if name == "relay-mtu" else 64)
        a.sendto(small, (other, 6002))
        check(receive(b) == (small, (public, 6001)), "below MTU")
        marker = bytes(1200 if name == "mtu" else 1232)
        before = fragmentation_failures()
    if name == "netem":
        run("tc qdisc add dev lan2 root netem delay 10ms loss 10% reorder 50%")
    if mode == Mode.BRIDGE:
        if dependent and not trial:
            # Allocate the destination-specific mapping first. Otherwise a
            # reverse packet can create a conntrack entry using the old port
            # before the first outbound probe, bypassing the SNAT rule.
            a.sendto(b"map", (other, 6002))
            check(receive(b) == (b"map", (public, 7001)), "peer mapping")
        if trial:
            # The gateway trial always puts the serving listener behind
            # the changing NAT, including the no-lease control.
            bridge(b, a, (other, 6002), (public, 6001), mtu)
        else:
            bridge(a, b, (public, 6001), (other, 6002), mtu)
        return
    count = 100 if name == "netem" else 1
    start = time.monotonic()
    for n in range(count):
        a.sendto(bytes([n]) + marker[1:], (other, 6002))
    arrivals = []
    while len(arrivals) < count:
        data, source = receive(b)
        if data is None:
            break
        arrivals.append((data[0], source, time.monotonic() - start))
    if name == "netem":
        order = [n for n, _, _ in arrivals]
        check(0 < len(order) < count and order != sorted(order), "loss and reorder")
        check(any(delay >= .009 for _, _, delay in arrivals), "delay")
    if name == "rebind":
        check(arrivals and arrivals[0][1] == (public, 7002), "new tuple")
    b.sendto(marker, (public, 6001))
    received, origin = receive(a)
    back = received == marker
    if name == "hairpin-off":
        check(not arrivals and not back, "hairpin disabled")
    if mtu:
        check(fragmentation_failures() > before, "no router MTU drop")
    if mtu or name == "one-way":
        check(not arrivals and back, "asymmetric delivery")
    usable = any(source == (public, 6001) for _, source, _ in arrivals) and back
    if trial:
        expected = trial.verify(arrivals, origin if back else None, public, other)
    else:
        expected = name in ("independent", "filter", "hairpin-on", "expiry", "netem")
    check(usable == expected, "same tuples")
    # Verify progress on the TCP stream opened before the impairment.
    control.sendall(b"control")
    check(channel.recv(7, socket.MSG_WAITALL) == b"control", "request")
    channel.sendall(b"output")
    check(control.recv(6, socket.MSG_WAITALL) == b"output", "response")
    print(case, "bidirectional" if usable else "fallback", "TCP OK")


if __name__ == "__main__":
    if sys.argv[1:] == ["--port-mapping"]:
        for trial in GatewayTrial:
            scenario(trial.value)
        sys.exit()
    if len(sys.argv) == 3:
        scenario(sys.argv[2], Mode(sys.argv[1]))
        sys.exit()
    for case in ("independent", "filter", "mapping", "mapping-filter", "hairpin-on",
                 "hairpin-off", "expiry", "rebind", "netem", "mtu", "relay-mtu", "one-way"):
        scenario(case)
