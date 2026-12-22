#!/usr/bin/env python3
"""Transfer checked TCP payloads from distinct LAN IPs through both NATs."""
import concurrent.futures
import contextlib
import hashlib
import math
import os
import select
import socket
import ssl
import statistics
import sys
import threading
import time
from pathlib import Path

ENDPOINT = ("198.51.100.2", 9000)
UDP443 = (ENDPOINT[0], 443)
DNS = (ENDPOINT[0], 53)
STREAM_MBPS = int(os.environ.get("UDP_STREAM_MBPS", "0"))
STREAM_SECONDS = int(os.environ.get("UDP_STREAM_SECONDS", "5"))
assert 0 <= STREAM_MBPS <= 20 and 1 <= STREAM_SECONDS <= 60
UDP_PROBES = [("UDP", ENDPOINT, 64)]
if os.environ.get("QUIC_PROBE") == "1" or STREAM_MBPS:
    # The echo endpoint measures datagram latency, not HTTP/3 performance.
    UDP_PROBES.append(("UDP/443", UDP443, 1351))
TCP_PROBE = os.environ.get("TCP_PROBE") == "1"
HTTPS_PROBE = os.environ.get("HTTPS_PROBE") == "1"
SITE = (ENDPOINT[0], 443)
REQUEST = b"GET / HTTP/1.1\r\nHost: site.test\r\nConnection: close\r\n\r\n"
BODY = bytes(range(256)) * 128
RESPONSE = (b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: "
            + str(len(BODY)).encode() + b"\r\n\r\n" + BODY)
COUNT = int(os.environ.get("FLOWS", "20"))
assert 1 <= COUNT <= 20
PROBE_CLIENTS = int(os.environ.get("PROBE_CLIENTS", "1"))
assert 1 <= PROBE_CLIENTS <= COUNT
TCP_BYTES = int(os.environ.get("TCP_PROBE_BYTES", "64"))
assert 1 <= TCP_BYTES <= 65536
BLOCK = 65536
SIZE = int(os.environ.get("MIB", "8")) * 1024 * 1024


def read_exact(s, length):
    # settimeout() uses a nonblocking fd. Even MSG_WAITALL can return a prefix.
    data = bytearray()
    while len(data) < length:
        part = s.recv(length - len(data))
        if not part:
            raise EOFError(f"TCP stream ended after {len(data)}/{length} bytes")
        data.extend(part)
    return data


def send(s):
    digest = hashlib.sha256()
    buf = bytearray(os.urandom(BLOCK))
    for i in range(SIZE // BLOCK):
        buf[:8] = i.to_bytes(8, "big")
        digest.update(buf)
        s.sendall(buf)
    checksum = digest.digest()
    if os.environ.get("SPLIT_DIGEST") == "1":
        s.sendall(checksum[:13])
        time.sleep(0.05)
        checksum = checksum[13:]
    s.sendall(checksum)
    if read_exact(s, 1) != b"K":
        raise ValueError("receiver did not confirm checksum")


def receive(s):
    digest = hashlib.sha256()
    remaining = SIZE
    while remaining:
        buf = s.recv(min(remaining, BLOCK))
        if not buf:
            raise EOFError(f"TCP stream ended with {remaining} bytes outstanding")
        digest.update(buf)
        remaining -= len(buf)
    if digest.digest() != read_exact(s, digest.digest_size):
        raise ValueError("SHA256 mismatch after receiving the complete digest")
    s.sendall(b"K")


def serve(s):
    with s:
        s.settimeout(90)
        assert s.getpeername()[0] == "198.51.100.1"
        op = s.recv(1)
        if op == b"D":
            send(s)
        elif op == b"U":
            receive(s)
        elif op == b"R":
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            while payload := s.recv(BLOCK):
                s.sendall(payload)


def site_context():
    cert = os.path.join(os.environ["HTTPS_DIR"], "site.pem")
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.num_tickets = 0
    ctx.load_cert_chain(cert, os.path.join(os.environ["HTTPS_DIR"], "site.key"))
    return ctx


def serve_https(listener, ctx):
    def request(s):
        with s:
            s.settimeout(10)
            assert s.getpeername()[0] == "198.51.100.1"
            with ctx.wrap_socket(s, server_side=True) as tls:
                if read_exact(tls, len(REQUEST)) != REQUEST:
                    raise ValueError("invalid test site request")
                tls.sendall(RESPONSE)

    while True:
        conn, _ = listener.accept()
        threading.Thread(target=request, args=(conn,), daemon=True).start()


def server():
    def echo(udp):
        while True:
            data, peer = udp.recvfrom(2048)
            assert peer[0] == "198.51.100.1"
            udp.sendto(data, peer)

    endpoints = [endpoint for _, endpoint, _ in UDP_PROBES]
    if os.environ.get("TEST_OUTAGE") == "1":
        endpoints.append(DNS)
    for endpoint in endpoints:
        udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        if STREAM_MBPS and endpoint == UDP443:
            # One echo socket drains up to 20 senders. A few milliseconds
            # of scheduling delay can fill Linux's default receive buffer.
            udp.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 2 * 1024 * 1024)
            actual = udp.getsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF)
            print(f"site UDP/443 SO_RCVBUF: {actual} bytes", flush=True)
        udp.bind(endpoint)
        threading.Thread(target=echo, args=(udp,), daemon=True).start()
    if HTTPS_PROBE:
        site = socket.create_server(SITE, backlog=64)
        threading.Thread(target=serve_https, args=(site, site_context()), daemon=True).start()
    with socket.create_server(ENDPOINT, backlog=64) as listener:
        print("ready", flush=True)
        while True:
            s, _ = listener.accept()
            threading.Thread(target=serve, args=(s,), daemon=True).start()


def tun_drops(pid):
    # Read the TUN in the Core process's namespace, not the LAN client's.
    dev = Path(f"/proc/{pid}/net/dev").read_text()
    fields = next(line.split(":", 1)[1].split() for line in dev.splitlines()
                  if line.strip().startswith("gt0:"))
    return int(fields[3]), int(fields[11])


def usage(pids):
    print(time.monotonic())
    for pid in pids:
        # Process user and kernel CPU time across all threads. comm may contain spaces.
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        cpu = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        print(cpu, *tun_drops(pid))


def measured(phase, fn, *args):
    # A single aggregate counter can hide bursts of lost ACKs during uploads.
    # Kernel WireGuard has no Core PIDs; the same traffic test runs without them.
    pids = dict(zip(("router", "vps"), sys.argv[2:]))
    before = {role: tun_drops(pid) for role, pid in pids.items()}
    fn(*args)
    for role, pid in pids.items():
        rx0, tx0 = before[role]
        rx, tx = tun_drops(pid)
        print(f"{role} TUN drops during {phase}: RX {rx-rx0}, TX {tx-tx0}")


def bench(op):
    def mark_start():
        nonlocal t0
        t0 = time.monotonic()

    t0 = 0
    workers = COUNT + PROBE_CLIENTS * (len(UDP_PROBES) + int(TCP_PROBE) + int(HTTPS_PROBE))
    if HTTPS_PROBE:
        https = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        https.minimum_version = ssl.TLSVersion.TLSv1_3
        https.load_verify_locations(cafile=os.path.join(os.environ["HTTPS_DIR"], "site.pem"))
    start = threading.Barrier(workers + 1, action=mark_start, timeout=30)
    stop = threading.Event()
    done = []

    def monitor(source, endpoint, length):
        latency = []
        lost = 0
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.bind(source)
            s.connect(endpoint)
            start.wait()
            while not stop.is_set() or not (latency or lost):
                payload = os.urandom(length)
                begin = time.monotonic()
                s.send(payload)
                try:
                    while True:
                        remaining = begin + 1 - time.monotonic()
                        if remaining <= 0:
                            raise TimeoutError
                        s.settimeout(remaining)
                        if s.recv(2048) == payload:
                            break
                except TimeoutError:
                    lost += 1
                else:
                    latency.append((time.monotonic() - begin) * 1000)
                stop.wait(0.02)
        return latency, lost

    def monitor_tcp(source):
        latency = []
        with socket.create_connection(ENDPOINT, timeout=10, source_address=source) as s:
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            s.sendall(b"R")
            start.wait()
            while not stop.is_set() or not latency:
                payload = os.urandom(TCP_BYTES)
                begin = time.monotonic()
                s.sendall(payload)
                if read_exact(s, len(payload)) != payload:
                    raise ValueError(f"TCP probe mismatch on {source[0]}")
                latency.append((time.monotonic() - begin) * 1000)
                stop.wait(0.02)
        return latency, 0

    def monitor_https(source):
        latency, lost = [], 0
        start.wait()
        while not stop.is_set() or not (latency or lost):
            begin = time.monotonic()
            try:
                with socket.create_connection(SITE, timeout=10, source_address=source) as s:
                    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    with https.wrap_socket(s, server_hostname="site.test") as tls:
                        if tls.session_reused:
                            raise ValueError("unexpected TLS session resumption")
                        tls.sendall(REQUEST)
                        if read_exact(tls, len(RESPONSE)) != RESPONSE:
                            raise ValueError(f"HTTPS probe mismatch on {source[0]}")
                        latency.append((time.monotonic() - begin) * 1000)
            except TimeoutError:
                lost += 1
            stop.wait(0.25)
        return latency, lost

    def transfer(i):
        with socket.socket() as s:
            s.settimeout(90)
            s.bind((f"192.168.50.{i + 2}", 0))
            try:
                s.connect(ENDPOINT)
                start.wait()
            except Exception:
                start.abort()
                raise
            direction = op if op != b"B" else (b"D" if i % 2 == 0 else b"U")
            s.sendall(direction)
            (receive if direction == b"D" else send)(s)
            done.append(time.monotonic())

    with concurrent.futures.ThreadPoolExecutor(workers) as pool:
        work = [pool.submit(transfer, i) for i in range(COUNT)]
        monitors = {name: [] for name, _, _ in UDP_PROBES}
        if TCP_PROBE:
            monitors["TCP"] = []
        if HTTPS_PROBE:
            monitors["HTTPS"] = []
        for i in range(PROBE_CLIENTS):
            source = (f"192.168.50.{i + 2}", 0)
            for name, addr, length in UDP_PROBES:
                monitors[name].append(pool.submit(monitor, source, addr, length))
            if TCP_PROBE:
                monitors["TCP"].append(pool.submit(monitor_tcp, source))
            if HTTPS_PROBE:
                monitors["HTTPS"].append(pool.submit(monitor_https, source))
        try:
            start.wait()
            for job in work:
                job.result()
            elapsed = max(done) - t0
        finally:
            stop.set()
    print({b"D": "download", b"U": "upload", b"B": "duplex aggregate"}[op],
          f"{COUNT} LAN IPs x {SIZE} B, SHA256 verified; {elapsed:.3f}s,"
          f" {COUNT * SIZE * 8 / elapsed / 1e6:.1f} Mbit/s")
    if COUNT > 1:
        print(f"Completion: first {min(done)-t0:.3f}s, median {statistics.median(done)-t0:.3f}s, "
              f"last {max(done)-t0:.3f}s")

    def p95(samples):
        return sorted(samples)[math.ceil(len(samples) * 0.95) - 1]

    for name, jobs in monitors.items():
        latency, lost, worst = [], 0, 0
        for i, job in enumerate(jobs):
            samples, failures = job.result()
            if not samples:
                raise RuntimeError(f"No valid {name} replies for LAN address {i+2} ({failures} timeouts)")
            latency.extend(samples)
            lost += failures
            worst = max(worst, p95(samples))
        print(f"{name} under load: {len(latency)} probes, median {statistics.median(latency):.1f} ms,"
              f" p95 {p95(latency):.1f} ms, {lost} timeout(s), worst of {len(jobs)} clients: {worst:.1f} ms p95")


def udp_counters(pid):
    # Each endpoint has a private network namespace. A full UDP socket at
    # either end can lose replies even with no drops on the TUNs.
    lines = Path(f"/proc/{pid}/net/snmp").read_text().splitlines()
    fields, values = (line.split()[1:] for line in lines if line.startswith("Udp:"))
    counters = dict(zip(fields, map(int, values)))
    return {key: counters[key] for key in ("InDatagrams", "OutDatagrams", "InErrors",
                                           "RcvbufErrors", "SndbufErrors", "InCsumErrors")}


def udp_streams():
    """Pace a sustained UDP/443 echo stream per LAN IP and count unique replies."""
    size = 1351
    interval = size * 8 / (STREAM_MBPS * 1e6)
    rounds = int(STREAM_SECONDS / interval)
    with contextlib.ExitStack() as stack:
        streams = {}
        for i in range(COUNT):
            s = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
            s.bind((f"192.168.50.{i + 2}", 0))
            s.connect(UDP443)
            s.setblocking(False)
            streams[s] = (os.urandom(size - 4), bytearray(rounds))

        def drain(deadline):
            while (delay := deadline - time.monotonic()) > 0:
                for s in select.select(list(streams), [], [], delay)[0]:
                    body, seen = streams[s]
                    while True:
                        try:
                            data = s.recv(2048)
                        except BlockingIOError:
                            break
                        n = int.from_bytes(data[:4], "big")
                        if data[4:] != body or n >= rounds:
                            raise ValueError(f"UDP payload mismatch on {s.getsockname()[0]}")
                        if seen[n]:
                            raise ValueError(f"Duplicate UDP reply on {s.getsockname()[0]}")
                        seen[n] = 1

        endpoints = {"LAN": "self", "site": os.environ["TEST_SITE_PID"]}
        before = {name: udp_counters(pid) for name, pid in endpoints.items()}
        start = time.monotonic()
        for n in range(rounds):
            seq = n.to_bytes(4, "big")
            for s, (body, _) in streams.items():
                s.send(seq + body)
            drain(start + (n + 1) * interval)
        duration = time.monotonic() - start
        drain(time.monotonic() + 1)
        received = [sum(seen) for _, seen in streams.values()]
        if min(received) == 0:
            raise RuntimeError(f"No UDP/443 echo on at least one LAN IP: {received}")
        total = COUNT * rounds
        goodput = sum(received) * size * 8 / duration / 1e6
        print(f"UDP/443 streams: {COUNT} LAN IPs x {STREAM_MBPS} Mbit/s for {duration:.3f}s,"
              f" {goodput:.1f} Mbit/s echoed, {total-sum(received)}/{total} replies missing,"
              f" worst client {rounds-min(received)}/{rounds} missing")
        for name, pid in endpoints.items():
            deltas = {key: n - before[name][key] for key, n in udp_counters(pid).items()}
            print(f"{name} UDP counters during streams:", deltas)


def recovery():
    # Keep one TCP socket per LAN address across the interruption. No retry
    # or reconnect at this layer: each socket must echo fresh bytes afterwards.
    ready = threading.Barrier(COUNT, action=lambda: print("ready", flush=True), timeout=10)

    def stream(i):
        source = (f"192.168.50.{i + 2}", 0)
        with socket.create_connection(ENDPOINT, timeout=45, source_address=source) as s:
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            s.sendall(b"R")
            longest = 0
            deadline = time.monotonic() + 60
            first = True
            while time.monotonic() < deadline:
                resumed = os.path.exists(sys.argv[2])
                payload = os.urandom(8192)
                t0 = time.monotonic()
                s.sendall(payload)
                if read_exact(s, len(payload)) != payload:
                    raise ValueError(f"TCP echo mismatch on {source[0]}")
                longest = max(longest, time.monotonic() - t0)
                if first:
                    ready.wait()
                    first = False
                elif resumed:
                    return longest
                time.sleep(.025)
        raise RuntimeError(f"no recovery on {source[0]}")

    with concurrent.futures.ThreadPoolExecutor(COUNT) as pool:
        results = list(pool.map(stream, range(COUNT)))
    print(f"{COUNT} existing TCP streams recovered, {max(results):.3f}s longest round trip")


def probe():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(2)
        for _, endpoint, _ in UDP_PROBES:
            s.connect(endpoint)
            for n in (32, 512, 1351, 1472):
                data = os.urandom(n)
                s.send(data)
                assert data == s.recv(2048)
            print(f"UDP port {endpoint[1]}: 32, 512, 1351, 1472 bytes OK")


def control():
    # Exercise the DNS scheduling class, without depending on an external resolver.
    with contextlib.ExitStack() as stack:
        replies = {}
        for i in range(COUNT):
            s = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
            s.bind((f"192.168.50.{i + 2}", 0))
            s.connect(DNS)
            s.settimeout(1)
            replies[s] = os.urandom(1200)
            s.send(replies[s])
        for s, payload in replies.items():
            assert s.recv(2048) == payload
        print(f"UDP/53: replies to all {COUNT} LAN IPs verified")


if __name__ == "__main__":
    if sys.argv[1] == "server":
        server()
    elif sys.argv[1] == "usage":
        usage(sys.argv[2:])
    elif sys.argv[1] == "bench":
        measured("download", bench, b"D")
        measured("upload", bench, b"U")
        if os.environ.get("DUPLEX") == "1":
            measured("duplex", bench, b"B")
        if STREAM_MBPS:
            measured("UDP streams", udp_streams)
    elif sys.argv[1] == "recovery":
        recovery()
    elif sys.argv[1] == "control":
        control()
    else:
        probe()
