import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import {
  formatBytes, isPrivateAddress, makeMediaHostCandidate, safeVideoFileName, safeVideoMime,
  sanitizeDescription, sha256Blob, Sha256,
} from '../../app/src/main/assets/core.mjs';

test('incremental SHA-256 matches Node crypto across padding boundaries and multiple updates', async () => {
  for (const length of [0, 1, 55, 56, 63, 64, 65, 119, 120, 127, 128, 129, 1024, 65536, 1048577]) {
    const input = Buffer.alloc(length);
    for (let i = 0; i < length; i += 1) input[i] = (i * 37 + 11) & 0xff;
    const hash = new Sha256();
    for (let offset = 0; offset < input.length; offset += 777) hash.update(input.subarray(offset, offset + 777));
    assert.equal(hash.digest(), createHash('sha256').update(input).digest('hex'), `length ${length}`);
    assert.equal(await sha256Blob(new Blob([input]), 113), createHash('sha256').update(input).digest('hex'), `blob length ${length}`);
  }
});

test('synthetic media candidates accept only a private IPv4 native endpoint', () => {
  const description = { type: 'offer', sdp: [
    'v=0', 'a=group:BUNDLE 0', 'm=audio 9 UDP/TLS/RTP/SAVPF 111', 'a=mid:0', 'a=ice-ufrag:remote123',
  ].join('\r\n') };
  const candidate = makeMediaHostCandidate(description, { ip: '192.168.1.8', port: 45678 });
  assert.equal(candidate.candidate, 'candidate:1 1 udp 2130706431 192.168.1.8 45678 typ host generation 0');
  assert.equal(candidate.sdpMid, '0');
  assert.equal(candidate.sdpMLineIndex, 0);
  assert.equal(candidate.usernameFragment, 'remote123');
  const cgnat = makeMediaHostCandidate(description, { ip: '100.64.1.2', port: 45678 });
  assert.match(cgnat.candidate, /100\.64\.1\.2 45678 typ host/);
  for (const ip of ['8.8.8.8', '127.0.0.1', '100.128.1.2', 'fd12::2', 'phone-abcd.local', '192.168.1.8 8.8.8.8']) {
    assert.throws(() => makeMediaHostCandidate(description, { ip, port: 45678 }), /private or carrier-grade IPv4/);
  }
  for (const port of [0, -1, 65536, '45678 typ relay']) {
    assert.throws(() => makeMediaHostCandidate(description, { ip: '10.0.0.2', port }), /invalid UDP port/);
  }
  assert.equal(isPrivateAddress('2001:4860:4860::8888'), false);
});

test('synthetic media candidate selects the first active BUNDLE mid', () => {
  const description = { type: 'answer', sdp: [
    'v=0', 'a=group:BUNDLE 0 2 1',
    'm=audio 0 UDP/TLS/RTP/SAVPF 111', 'a=mid:0',
    'm=video 9 UDP/TLS/RTP/SAVPF 96', 'a=mid:1', 'a=ice-ufrag:video123',
    'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'a=mid:2', 'a=ice-ufrag:video123',
  ].join('\r\n') };
  const candidate = makeMediaHostCandidate(description, { ip: '10.0.0.2', port: 45678 });
  assert.equal(candidate.sdpMid, '2');
  assert.equal(candidate.sdpMLineIndex, 2);
  assert.equal(candidate.usernameFragment, 'video123');
});

test('candidate sanitization removes every signaled route and end marker', () => {
  const description = {
    type: 'offer',
    sdp: [
      'v=0',
      'o=- 1 2 IN IP4 192.168.1.8',
      'c=IN IP4 192.168.1.8',
      'a=group:BUNDLE 0',
      'm=audio 9 UDP/TLS/RTP/SAVPF 111',
      'a=mid:0',
      'a=candidate:1 1 udp 1 192.168.1.8 5000 typ host',
      'a=candidate:2 1 udp 1 203.0.113.7 6000 typ host',
      'a=candidate:3 1 udp 1 192.168.1.8 7000 typ srflx raddr 0.0.0.0 rport 0',
      'a=candidate:4 1 udp 1 192.168.1.8 8000 typ relay',
      'a=end-of-candidates',
    ].join('\r\n'),
  };
  const filtered = sanitizeDescription(description).sdp;
  assert.doesNotMatch(filtered, /a=candidate:/i);
  assert.doesNotMatch(filtered, /end-of-candidates/i);
  assert.doesNotMatch(filtered, /192\.168\.1\.8|203\.0\.113\.7/);
  assert.match(filtered, /o=- 1 2 IN IP4 0\.0\.0\.0/);
  assert.match(filtered, /c=IN IP4 0\.0\.0\.0/);
});

test('candidate sanitization removes malformed and previously accepted LAN candidate lines', () => {
  const description = {
    type: 'answer',
    sdp: [
      'v=0',
      'a=Candidate:1 1 udp 1 192.168.1.8 45678 typ host',
      'a=candidate:2 1 UDP 1 8.8.8.8 45678 typ host',
      ' a=candidate:3 1 UDP 1 10.0.0.2 45678 typ host',
      'a=end-of-candidates',
    ].join('\r\n'),
  };
  const filtered = sanitizeDescription(description).sdp;
  assert.doesNotMatch(filtered, /candidate:|end-of-candidates/i);
});

test('video export accepts only supported containers and safe matching filenames', () => {
  assert.equal(safeVideoMime('video/webm;codecs=vp8,opus'), 'video/webm;codecs=vp8,opus');
  assert.equal(safeVideoMime('video/mp4;codecs=avc1.42e01e,mp4a.40.2'), 'video/mp4;codecs=avc1.42e01e,mp4a.40.2');
  assert.equal(safeVideoFileName('Camera 2-2026-12-16.webm', 'video/webm'), 'Camera 2-2026-12-16.webm');
  assert.throws(() => safeVideoMime('image/png'), /Only WebM or MP4/);
  assert.throws(() => safeVideoMime('video/webm;codecs=av1,opus'), /Only WebM or MP4/);
  assert.throws(() => safeVideoFileName('../video.mp4', 'video/mp4'), /filename is invalid/);
  assert.throws(() => safeVideoFileName('video.exe', 'video/mp4'), /extension does not match/);
});

test('file size labels stay compact and bounded', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(1024), '1.0 KB');
  assert.equal(formatBytes(1024 * 1024), '1.0 MB');
  assert.equal(formatBytes(1024 ** 3), '1.0 GB');
});
