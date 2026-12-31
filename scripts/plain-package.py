#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""A Linux package with its content uncompressed: the same package for the
package manager, but a form a delta update can rebuild from the installed
program (crates/sentient-installer-core/src/delta.rs), which a compressed one
is not. The package itself is not published in this form, only its delta.

  plain-package.py plain <package> <out>            .deb, .rpm or .pkg.tar.zst
  plain-package.py program <package> <path> <out>   the file <path> inside it

The output depends on the package alone. Needs `zstd` and `xz`.
"""
import gzip, hashlib, io, lzma, os, struct, subprocess, sys, tarfile


def unpack(data):
    """`data` decompressed, whichever of the usual formats it has."""
    if data[:2] == b"\x1f\x8b":
        return gzip.decompress(data)
    if data[:6] == b"\xfd7zXZ\0":
        return lzma.decompress(data)
    if data[:4] == b"\x28\xb5\x2f\xfd":
        return subprocess.run(["zstd", "-dcq", "--long=31"], input=data, stdout=subprocess.PIPE, check=True).stdout
    return data


def deb_members(data):
    if data[:8] != b"!<arch>\n":
        sys.exit("not a .deb")
    at = 8
    while at + 60 <= len(data):
        head = data[at:at + 60]
        size = int(head[48:58])
        yield head, data[at + 60:at + 60 + size]
        at += 60 + size + size % 2


def plain_deb(data):
    out = [b"!<arch>\n"]
    for head, body in deb_members(data):
        name = head[:16].decode().strip().rstrip("/")
        if name.startswith(("control.tar", "data.tar")):
            name, body = name.split(".tar")[0] + ".tar", unpack(body)
        out.append(name.encode().ljust(16) + head[16:48] + str(len(body)).encode().ljust(10) + head[58:60] + body + b"\n" * (len(body) % 2))
    return b"".join(out)


def rpm_header(data, at):
    """The header at `at`: {tag: (type, offset of its value, count)}, its end."""
    if data[at:at + 3] != b"\x8e\xad\xe8":
        sys.exit("not an .rpm this reads")
    n, size = struct.unpack(">II", data[at + 8:at + 16])
    store = at + 16 + 16 * n
    tags = {}
    for i in range(n):
        tag, kind, offset, count = struct.unpack(">IIII", data[at + 16 + 16 * i:at + 32 + 16 * i])
        tags[tag] = (kind, store + offset, count)
    return tags, store + size


def plain_rpm(data):
    """The payload as it is, called "gzip" (which rpm reads uncompressed too:
    zlib passes on what is not compressed). Every digest is made again; all
    keep their length, so nothing in the headers moves."""
    data = bytearray(data)
    signature, end = rpm_header(data, 96)
    start = end + -end % 8
    header, body = rpm_header(data, start)
    if any(t in signature for t in (267, 268, 1002, 1005)):  # DSA, RSA, PGP, GPG
        sys.exit("a signed .rpm cannot be rewritten")
    payload = unpack(bytes(data[body:]))
    name = header[1125][1]  # PAYLOADCOMPRESSOR
    old = bytes(data[name:data.index(b"\0", name)])
    if len(old) != 4:
        sys.exit(f"payload compressor {old.decode()}: not handled")
    data[name:name + 4] = b"gzip"

    def put(tags, tag, value):
        if tag in tags:
            at = tags[tag][1]
            data[at:at + len(value)] = value

    put(header, 5092, hashlib.sha256(payload).hexdigest().encode())  # PAYLOADDIGEST
    head = bytes(data[start:body])
    put(signature, 273, hashlib.sha256(head).hexdigest().encode())   # SHA256 of the header
    put(signature, 269, hashlib.sha1(head).hexdigest().encode())     # SHA1 of the header
    put(signature, 1004, hashlib.md5(head + payload).digest())       # MD5 of both
    put(signature, 1000, struct.pack(">I", len(head) + len(payload)))  # their size
    put(signature, 270, struct.pack(">Q", len(head) + len(payload)))
    return bytes(data[:body]) + payload


def cpio_find(data, path):
    at = 0
    while data[at:at + 5] == b"07070":
        f = [int(data[at + 6 + 8 * i:at + 14 + 8 * i], 16) for i in range(13)]
        size, namesize = f[6], f[11]
        name = data[at + 110:at + 110 + namesize - 1].decode()
        body = at + 110 + namesize
        body += -body % 4
        if name.lstrip("./") == path:
            return data[body:body + size]
        at = body + size
        at += -at % 4
    return None


def tar_find(data, path):
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        m = next((m for m in t if m.isfile() and m.name.lstrip("./") == path), None)
        return m and t.extractfile(m).read()


def program(name, data, path):
    path = path.lstrip("/")
    if name.endswith(".deb"):
        found = next((tar_find(unpack(b), path) for h, b in deb_members(data) if h.startswith(b"data.tar")), None)
    elif name.endswith(".rpm"):
        end = rpm_header(data, 96)[1]
        found = cpio_find(unpack(data[rpm_header(data, end + -end % 8)[1]:]), path)
    else:
        found = tar_find(unpack(data), path)
    return found or sys.exit(f"{name}: no {path} inside")


def main():
    args = sys.argv[1:]
    if len(args) not in (3, 4) or args[0] != {3: "plain", 4: "program"}[len(args)]:
        sys.exit(__doc__)
    data = open(args[1], "rb").read()
    name = os.path.basename(args[1])
    if args[0] == "program":
        out = program(name, data, args[2])
    elif name.endswith(".deb"):
        out = plain_deb(data)
    elif name.endswith(".rpm"):
        out = plain_rpm(data)
    else:
        out = unpack(data)
    with open(args[-1], "wb") as f:
        f.write(out)


if __name__ == "__main__":
    main()
