"""zstd files written by hand: real compression by node, and frames made of raw
or run-length blocks, so that a few bytes unpack to gigabytes."""
import struct, subprocess


def packed(data):
    """As a compressor writes it."""
    return subprocess.run(['node', '-e', "const z=require('zlib'),c=[];process.stdin.on('data',d=>c.push(d)).on('end',()=>process.stdout.write(z.zstdCompressSync(Buffer.concat(c))))"], input=data, capture_output=True, check=True).stdout


def frame(blocks):
    """blocks: bytes (kept as they are) or (byte, count)."""
    out = struct.pack('<I', 0xFD2FB528) + bytes([0, 0x38]); BIG = 128 << 10; parts = []       # window of 128 KB
    for b in blocks:
        if isinstance(b, bytes): parts += [(0, len(p), p) for p in (b[i:i + BIG] for i in range(0, len(b), BIG))]
        else:
            byte, n = b
            while n: k = min(n, BIG); parts.append((1, k, byte)); n -= k
    for i, (kind, size, data) in enumerate(parts): out += struct.pack('<I', size << 3 | kind << 1 | (i == len(parts) - 1))[:3] + data
    return out
