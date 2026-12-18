const SHA_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

const rotateRight = (v, n) => (v >>> n) | (v << (32 - n));

export class Sha256 {
  constructor() {
    this.state = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
    this.buffer = new Uint8Array(64);
    this.bufferLength = 0;
    this.bytesHashed = 0;
    this.finished = false;
  }

  update(input) {
    if (this.finished) throw new Error('SHA-256 is already finalized');
    const data = input instanceof Uint8Array ? input : new Uint8Array(input);
    let offset = 0;
    this.bytesHashed += data.length;
    if (this.bufferLength) {
      const take = Math.min(64 - this.bufferLength, data.length);
      this.buffer.set(data.subarray(0, take), this.bufferLength);
      this.bufferLength += take;
      offset = take;
      if (this.bufferLength === 64) {
        this._compress(this.buffer);
        this.bufferLength = 0;
      }
    }
    while (offset + 64 <= data.length) {
      this._compress(data.subarray(offset, offset + 64));
      offset += 64;
    }
    if (offset < data.length) {
      this.buffer.set(data.subarray(offset), 0);
      this.bufferLength = data.length - offset;
    }
    return this;
  }

  _compress(chunk) {
    const w = new Uint32Array(64);
    for (let i = 0; i < 16; i += 1) {
      const j = i * 4;
      w[i] = ((chunk[j] << 24) | (chunk[j + 1] << 16) | (chunk[j + 2] << 8) | chunk[j + 3]) >>> 0;
    }
    for (let i = 16; i < 64; i += 1) {
      const x = w[i - 15], y = w[i - 2];
      const s0 = rotateRight(x, 7) ^ rotateRight(x, 18) ^ (x >>> 3);
      const s1 = rotateRight(y, 17) ^ rotateRight(y, 19) ^ (y >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let [a, b, c, d, e, f, g, h] = this.state;
    for (let i = 0; i < 64; i += 1) {
      const s1 = rotateRight(e, 6) ^ rotateRight(e, 11) ^ rotateRight(e, 25);
      const ch = (e & f) ^ (~e & g);
      const t1 = (h + s1 + ch + SHA_K[i] + w[i]) >>> 0;
      const s0 = rotateRight(a, 2) ^ rotateRight(a, 13) ^ rotateRight(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (s0 + maj) >>> 0;
      h = g; g = f; f = e; e = (d + t1) >>> 0;
      d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    const v = [a, b, c, d, e, f, g, h];
    for (let i = 0; i < 8; i += 1) this.state[i] = (this.state[i] + v[i]) >>> 0;
  }

  digest() {
    if (!this.finished) {
      const bitLength = this.bytesHashed * 8;
      this.buffer[this.bufferLength++] = 0x80;
      if (this.bufferLength > 56) {
        this.buffer.fill(0, this.bufferLength);
        this._compress(this.buffer);
        this.bufferLength = 0;
      }
      this.buffer.fill(0, this.bufferLength, 56);
      const high = Math.floor(bitLength / 0x100000000);
      const low = bitLength >>> 0;
      for (let i = 0; i < 4; i += 1) {
        this.buffer[56 + i] = (high >>> (24 - 8 * i)) & 0xff;
        this.buffer[60 + i] = (low >>> (24 - 8 * i)) & 0xff;
      }
      this._compress(this.buffer);
      this.finished = true;
    }
    return Array.from(this.state, (v) => v.toString(16).padStart(8, '0')).join('');
  }
}

export async function sha256Blob(blob, chunkSize = 1024 * 1024) {
  const hash = new Sha256();
  for (let offset = 0; offset < blob.size; offset += chunkSize) {
    hash.update(new Uint8Array(await blob.slice(offset, offset + chunkSize).arrayBuffer()));
  }
  return hash.digest();
}

export function isPrivateAddress(value) {
  const address = String(value || '').replace(/^\[|\]$/g, '').toLowerCase().split('%')[0];
  if (address.endsWith('.local')) return true;
  if (/^(localhost|127(?:\.\d{1,3}){3})$/.test(address)) return true;
  const ipv4 = address.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4) {
    const [, a, b] = ipv4.map(Number);
    if (ipv4.slice(1).some((octet) => octet > 255)) return false;
    return a === 10 || a === 192 && b === 168 || a === 172 && b >= 16 && b <= 31 || a === 169 && b === 254;
  }
  return address.includes(':') && (address === '::1' || address.startsWith('fe80:') || address.startsWith('fc') || address.startsWith('fd'));
}

export function sanitizeDescription(description) {
  if (!description || typeof description.sdp !== 'string') return description;
  const lines = description.sdp.split(/\r?\n/);
  const kept = lines.flatMap((line) => {
    const attribute = line.trim();
    if (/^a=(?:candidate:|end-of-candidates(?:\s|$)|remote-candidates(?:\s|$))/i.test(attribute)) return [];
    if (/^c=IN IP4\s+/i.test(attribute)) return ['c=IN IP4 0.0.0.0'];
    if (/^c=IN IP6\s+/i.test(attribute)) return ['c=IN IP6 ::'];
    if (/^o=\S+\s+\S+\s+\S+\s+IN IP4\s+/i.test(attribute)) {
      return [attribute.replace(/\s+IN IP4\s+\S+$/i, ' IN IP4 0.0.0.0')];
    }
    if (/^o=\S+\s+\S+\s+\S+\s+IN IP6\s+/i.test(attribute)) {
      return [attribute.replace(/\s+IN IP6\s+\S+$/i, ' IN IP6 ::')];
    }
    return [line];
  });
  return { type: description.type, sdp: kept.join('\r\n') };
}

function isPrivateMediaAddress(value) {
  const address = String(value || '').trim();
  const ipv4 = address.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (!ipv4 || ipv4.slice(1).some((octet) => Number(octet) > 255)) return false;
  const octets = ipv4.slice(1).map(Number);
  return octets[0] === 10
    || octets[0] === 192 && octets[1] === 168
    || octets[0] === 172 && octets[1] >= 16 && octets[1] <= 31
    || octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127;
}

export function makeMediaHostCandidate(description, endpoint) {
  if (!description || typeof description.sdp !== 'string') throw new Error('The remote media description is unavailable.');
  if (!endpoint || !isPrivateMediaAddress(endpoint.ip)) throw new Error('The native media adapter must use a private or carrier-grade IPv4 address.');
  const port = Number(endpoint.port);
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('The native media bridge returned an invalid UDP port.');
  const ip = String(endpoint.ip).trim();

  const lines = description.sdp.split(/\r?\n/);
  const sections = [];
  let section = null;
  let sessionUfrag = '';
  const bundles = [];
  for (const line of lines) {
    const text = line.trim();
    if (/^m=/i.test(text)) {
      const fields = text.slice(2).trim().split(/\s+/);
      const portField = fields[1] || '';
      section = { index: sections.length, port: Number(portField.split('/')[0]), mid: '', ufrag: '' };
      sections.push(section);
      continue;
    }
    const bundle = text.match(/^a=group:BUNDLE(?:\s+(.+))?$/i);
    if (bundle) {
      bundles.push((bundle[1] || '').trim().split(/\s+/).filter(Boolean));
      continue;
    }
    const mid = text.match(/^a=mid:(\S+)$/i);
    if (mid && section) { section.mid = mid[1]; continue; }
    const ufrag = text.match(/^a=ice-ufrag:(\S+)$/i);
    if (ufrag) {
      if (section) section.ufrag = ufrag[1];
      else sessionUfrag = ufrag[1];
    }
  }

  const bundleMids = bundles.flat();
  const active = bundleMids.map((mid) => sections.find((candidate) => candidate.mid === mid))
    .find((candidate) => candidate && Number.isFinite(candidate.port) && candidate.port > 0 && candidate.mid);
  if (!active) throw new Error('The remote media description has no active BUNDLE media section.');

  const usernameFragment = active.ufrag || sessionUfrag;
  const candidate = `candidate:1 1 udp 2130706431 ${ip} ${port} typ host generation 0`;
  const init = { candidate, sdpMid: active.mid, sdpMLineIndex: active.index };
  if (usernameFragment) init.usernameFragment = usernameFragment;
  return init;
}

export function safeFileName(name) {
  const cleaned = String(name || 'recording.webm').replace(/[\\/\0-\x1f\x7f]/g, '_').trim();
  return cleaned.slice(0, 120) || 'recording.webm';
}

export function safeVideoMime(value) {
  const mime = String(value || '').trim().toLowerCase();
  if (/^video\/webm(?:;\s*codecs=(?:vp8|vp9)(?:,opus)?)?$/.test(mime)) return mime;
  if (/^video\/mp4(?:;\s*codecs=avc1\.[0-9a-f]{6},mp4a\.40\.\d+)?$/.test(mime)) return mime;
  throw new Error('Only WebM or MP4 camera recordings are accepted.');
}

export function safeVideoFileName(value, mime) {
  const name = String(value || '');
  if (!name || /[\\/\0-\x1f\x7f]/.test(name)) throw new Error('The recording filename is invalid.');
  const safe = safeFileName(name);
  if (safe !== name || safe.length > 120) throw new Error('The recording filename is invalid.');
  const ext = safeVideoMime(mime).startsWith('video/mp4') ? '.mp4' : '.webm';
  if (!safe.toLowerCase().endsWith(ext)) throw new Error('The recording extension does not match its video format.');
  return safe;
}

export function formatBytes(size) {
  if (!Number.isFinite(size) || size <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB'];
  const index = Math.min(Math.floor(Math.log(size) / Math.log(1024)), units.length - 1);
  const value = size / (1024 ** index);
  return `${value >= 10 || index === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[index]}`;
}
