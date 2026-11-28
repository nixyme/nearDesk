#!/usr/bin/env python3
"""Exercise the built hbbs over real TCP/UDP sockets in an isolated temporary database."""
import argparse
import base64
import contextlib
import json
from pathlib import Path
import socket
import subprocess
import tempfile
import time


def varint(n):
    out = bytearray()
    while n >= 128:
        out.append((n & 127) | 128)
        n >>= 7
    out.append(n)
    return bytes(out)


def message(**fields):
    out = b''
    for key, value in fields.items():
        number = int(key[1:])
        if isinstance(value, str):
            value = value.encode()
        if isinstance(value, int):
            out += varint(number << 3) + varint(value)
        else:
            out += varint((number << 3) | 2) + varint(len(value)) + value
    return out


def decode(raw):
    at = 0
    def integer():
        nonlocal at
        value = shift = 0
        while True:
            byte = raw[at]; at += 1
            value |= (byte & 127) << shift
            if byte < 128: return value
            shift += 7
    result = {}
    while at < len(raw):
        tag = integer(); kind = tag & 7
        if kind == 0:
            value = integer()
        elif kind == 2:
            size = integer(); value = raw[at:at+size]; at += size
        else:
            raise ValueError('Unexpected wire type')
        result[tag >> 3] = value
    return result


def frame(raw):
    width = next(n for n in range(1, 5) if len(raw) < 1 << (8 * n - 2))
    return ((len(raw) << 2) | (width - 1)).to_bytes(width, 'little') + raw


def read_exact(stream, n):
    data = b''
    while len(data) < n:
        part = stream.recv(n-len(data))
        if not part: raise EOFError('Signaling connection closed early')
        data += part
    return data


def receive(stream):
    first = read_exact(stream, 1)
    width = (first[0] & 3) + 1
    count = int.from_bytes(first + read_exact(stream, width-1), 'little') >> 2
    return decode(read_exact(stream, count))


def tcp(port, ip='127.0.0.1'):
    family = socket.AF_INET6 if ':' in ip else socket.AF_INET
    stream = socket.socket(family); stream.settimeout(3)
    stream.bind((ip, 0)); stream.connect(('::1' if family == socket.AF_INET6 else '127.0.0.1', port))
    return stream


def check_shared_ip(port, peer, peer_id, key, offer, v6):
    shared_ip = peer.getsockname()[0]
    ipv6 = peer.family == socket.AF_INET6
    server = ('::1' if ipv6 else '127.0.0.1', port)
    with tcp(port, shared_ip) as plain, tcp(port, shared_ip) as ice:
        plain.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test'))))
        local_request = decode(decode(peer.recv(4096))[12])
        ice.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test', f7=23456, f10=v6, f12=offer))))
        forwarded = decode(peer.recv(16384))
        assert 9 in forwarded, 'shared-IP request lost its UDP mapping and WebRTC offer in FetchLocalAddr'
        punch = decode(forwarded[9])
        assert punch[4] == 23456 and punch[7] == v6 and punch[10] == offer.encode()
        assert punch[1] != local_request[1]

        # Return the two replies in reverse order, on the transports used by the desktop host.
        peer.sendto(message(f10=message(f1=punch[1], f2=peer_id, f7=v6, f8='shared-ip-answer')), server)
        answer = decode(receive(ice)[11])
        assert answer[9] == 1 and answer[11] == v6 and answer[12] == b'shared-ip-answer'
        with tcp(port, shared_ip) as responder:
            responder.sendall(frame(message(f13=message(f1=local_request[1], f2=v6, f4=peer_id))))
        plain_reply = decode(receive(plain)[11])
        assert plain_reply[6] == 1 and plain_reply[1] == v6

        local_ip, remote_ip = ('fd00::12', 'fd00::14') if ipv6 else ('192.168.7.12', '192.168.7.14')
        laptop = json.dumps({'candidate': f'candidate:1 1 udp 2130706431 {local_ip} 42000 typ host', 'sdpMid': '0'})
        desktop = json.dumps({'candidate': f'candidate:2 1 udp 2130706431 {remote_ip} 43000 typ host', 'sdpMid': '0'})
        ice.sendall(frame(message(f29=message(f1=peer_id, f3=key, f4=laptop))))
        assert decode(decode(peer.recv(4096))[29])[4] == laptop.encode()
        with tcp(port, shared_ip) as responder:
            responder.sendall(frame(message(f29=message(f2=punch[1], f3=key, f4=desktop))))
        assert decode(receive(ice)[29])[4] == desktop.encode()


def check_shared_ip_udp(port, peer, peer_id):
    with tcp(port, peer.getsockname()[0]) as controller:
        controller.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test', f7=30127))))
        forwarded = decode(peer.recv(4096))
        assert 9 in forwarded, 'shared-IP UDP-only request lost its mapped port'
        punch = decode(forwarded[9])
        assert punch[4] == 30127
        peer.sendto(message(f10=message(f1=punch[1], f2=peer_id)), ('127.0.0.1', port))
        assert decode(receive(controller)[11])[9] == 1


def register(peer, server, peer_id):
    peer.sendto(message(f15=message(f1=peer_id, f2=b'test-uuid', f3=b'a'*32)), server)
    assert decode(decode(peer.recv(4096))[16]).get(1, 0) == 0
    peer.sendto(message(f6=message(f1=peer_id)), server)
    assert not decode(decode(peer.recv(4096))[7]).get(1, 0)


def check_roaming(port, old_peer, peer_id, key, offer, new_ip):
    family = socket.AF_INET6 if ':' in new_ip else socket.AF_INET
    server = ('::1' if family == socket.AF_INET6 else '127.0.0.1', port)
    with tcp(port) as controller, socket.socket(family, socket.SOCK_DGRAM) as moved:
        moved.bind((new_ip, 0)); moved.settimeout(2)
        controller.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test', f12=offer))))
        route = decode(decode(old_peer.recv(4096))[9])[1]
        register(moved, server, peer_id)
        candidate = json.dumps({'candidate': 'candidate:3 1 udp 2130706431 192.168.7.14 41000 typ host'})
        controller.sendall(frame(message(f29=message(f1=peer_id, f3=key, f4=candidate))))
        assert decode(decode(moved.recv(4096))[29])[4] == candidate.encode()
        with tcp(port, new_ip) as responder:
            responder.sendall(frame(message(f29=message(f2=route, f3=key, f4=candidate))))
        assert decode(receive(controller)[29])[4] == candidate.encode()


def check(binary):
    # The listeners are three consecutive ports; use a dedicated high port for this test.
    port = 49136
    with tempfile.TemporaryDirectory(prefix='neardesk-signaling-') as root:
        with open(Path(root)/'server.log', 'wb') as log:
            process = subprocess.Popen([str(binary), '-p', str(port), '-k', 'compat-test'], cwd=root,
                                       stdout=log, stderr=log)
            try:
                for _ in range(100):
                    if process.poll() is not None:
                        raise RuntimeError((Path(root)/'server.log').read_text())
                    try:
                        with tcp(port): pass
                        break
                    except OSError: time.sleep(0.1)
                else: raise RuntimeError('Test listener did not start')
                run_protocol(port)
            finally:
                process.terminate()
                try: process.wait(timeout=5)
                except subprocess.TimeoutExpired: process.kill(); process.wait()


def run_protocol(port):
    address = ('127.0.0.1', port)
    peer_id = 'compat001'
    peer = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    peer.bind(('127.0.0.2', 0)); peer.settimeout(3)
    with contextlib.closing(peer):
        peer.sendto(message(f20=b''), address)
        assert decode(decode(peer.recv(4096))[21])[1] == peer.getsockname()[1]
        register(peer, address, peer_id)
        key = 'sha-256 ' + ':'.join(['AB']*32)
        offer = 'webrtc://' + base64.b64encode(json.dumps({'sdp': 'v=0\r\na=fingerprint:'+key+'\r\n'}).encode()).decode()
        v6 = socket.inet_pton(socket.AF_INET6, '2001:db8::1') + (3456).to_bytes(2, 'little')
        with tcp(port) as controller:
            controller.sendall(frame(message(f8=message(f1=peer_id, f2=2, f3='compat-test', f7=23456, f10=v6, f12=offer))))
            request = decode(decode(peer.recv(16384))[9]); route = request[1]
            assert request[4] == 23456 and request[7] == v6 and request[10] == offer.encode()
            # A foreign socket or session cannot inject candidates into the registered request.
            with tcp(port, '127.0.0.3') as attacker:
                attacker.sendall(frame(message(f29=message(f2=route, f3=key, f4='candidate:bad'))))
            with tcp(port, '127.0.0.2') as responder:
                responder.sendall(frame(message(f19=message(f1=route, f4=peer_id, f10=v6, f12='answer'))))
            answer = decode(receive(controller)[19])
            assert answer[10] == v6 and answer[12] == b'answer'
            controller.sendall(frame(message(f29=message(f1=peer_id, f3=key, f4='candidate:offer'))))
            assert decode(decode(peer.recv(4096))[29])[4] == b'candidate:offer'
            with tcp(port, '127.0.0.2') as responder:
                for value in ('candidate:answer1', 'candidate:answer2'):
                    responder.sendall(frame(message(f29=message(f2=route, f3=key, f4=value))))
                    assert decode(receive(controller)[29])[4] == value.encode()
        # Old TCP punching still completes without opening a persistent ICE route.
        with tcp(port) as controller:
            controller.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test'))))
            request = decode(decode(peer.recv(4096))[9])
            with tcp(port, '127.0.0.2') as responder:
                responder.sendall(frame(message(f10=message(f1=request[1], f2=peer_id))))
            assert 1 in decode(receive(controller)[11])
        # UDP punch responses return on the requesting TCP connection, reporting is_udp.
        with tcp(port) as controller:
            controller.sendall(frame(message(f8=message(f1=peer_id, f3='compat-test', f7=23456))))
            request = decode(decode(peer.recv(4096))[9])
            peer.sendto(message(f10=message(f1=request[1], f2=peer_id)), address)
            response = decode(receive(controller)[11]); assert response[9] == 1
        check_shared_ip(port, peer, peer_id, key, offer, v6)
        check_shared_ip_udp(port, peer, peer_id)
        for case, new_ip in [('port', '127.0.0.2'), ('ipv4', '127.0.0.3'), ('ipv6', '::1')]:
            roaming_id = 'roaming-' + case
            register(peer, address, roaming_id)
            check_roaming(port, peer, roaming_id, key, offer, new_ip)
        with socket.socket(socket.AF_INET6, socket.SOCK_DGRAM) as peer6:
            peer6.bind(('::1', 0)); peer6.settimeout(3)
            register(peer6, ('::1', port), 'ipv6only1')
            check_shared_ip(port, peer6, 'ipv6only1', key, offer, v6)
    print(json.dumps({'udp_nat_echo': True, 'direct_fields': True, 'trickle_after_answer': True,
                      'foreign_ice_rejected': True, 'legacy_tcp': True, 'udp_return_route': True,
                      'shared_ip_lan_and_ice': True, 'shared_ip_udp': True,
                      'nat_rebinding': True, 'ipv4_roaming': True, 'ipv6_roaming': True,
                      'ipv6_only_signaling': True}))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    check(parser.parse_args().binary.resolve())
