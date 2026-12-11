#!/usr/bin/env python3
"""Lecteur indépendant du format Ardoise v1, écrit d'après la seule
spécification (docs/design/conception.md, section 5), sans rien partager
avec le code Rust. Il imprime la liste d'un volume au format des vecteurs
(`chemin<TAB>genre<TAB>taille<TAB>crc32c`) ; `check.sh` exige qu'elle
égale `tests/vecteurs/reference.txt`. Deux lectures écrites séparément
qui s'accordent : la spécification dit ce que le code fait.

Usage : outils/lire.py IMAGE
"""

import struct
import sys

BS = 4096


def _table():
    poly = 0x82F63B78
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ poly if c & 1 else c >> 1
        t.append(c)
    return t


_T = _table()


def crc32c(data):
    c = 0xFFFFFFFF
    for b in data:
        c = _T[(c ^ b) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF


class Image:
    def __init__(self, raw):
        if len(raw) % BS:
            raise ValueError("taille non multiple du bloc")
        self.raw = raw
        self.n = len(raw) // BS

    def block(self, i):
        if not 0 <= i < self.n:
            raise ValueError(f"bloc {i} hors du volume")
        return self.raw[i * BS:(i + 1) * BS]

    def superblock(self):
        n = self.n
        best = None
        for pos in (0, 1, n - 2, n - 1):
            b = self.block(pos)
            if b[:8] != b"ARDOISE\0":
                continue
            (s,) = struct.unpack_from("<Q", b, 4088)
            if s != crc32c(b[:4088]):
                continue
            expected = {0: (0, 0), 1: (1, 0), n - 2: (0, 1), n - 1: (1, 1)}[pos]
            if (b[11], b[12]) != expected:
                continue
            (total, gen) = struct.unpack_from("<QQ", b, 24)
            if total != n or gen % 2 != expected[0]:
                continue
            if best is None or gen > best[0]:
                best = (gen, b)
        if best is None:
            raise ValueError("aucun superbloc valide")
        self.gen = best[0]
        return best[1]

    def follow(self, ptr, kind, level):
        blk, birth, s, k, lv = struct.unpack_from("<QQQBB", ptr, 0)
        if blk == 0:
            return None
        if k != kind or lv != level or not 1 <= birth <= self.gen:
            raise ValueError(f"pointeur incohérent vers {blk}")
        if blk in (0, 1, self.n - 2, self.n - 1):
            raise ValueError("pointeur vers un superbloc")
        b = self.block(blk)
        if crc32c(b) != s:
            raise ValueError(f"somme fausse au bloc {blk}")
        if kind in (3, 4, 5):
            if b[0] != kind or b[1] != level:
                raise ValueError(f"en-tête faux au bloc {blk}")
            (wgen,) = struct.unpack_from("<Q", b, 16)
            if wgen != birth:
                raise ValueError(f"génération d'écriture fausse au bloc {blk}")
        return b


class Volume:
    def __init__(self, raw):
        self.img = Image(raw)
        sb = self.img.superblock()
        self.table = sb[56:88]
        self.table_level = sb[56 + 25]

    def node(self, oid):
        h = self.table_level + 1
        if oid >= 128 ** h:
            raise ValueError(f"objet {oid} hors de la table")
        ptr, level = self.table, self.table_level
        while True:
            b = self.img.follow(ptr, 2, level)
            if b is None:
                raise ValueError(f"objet {oid} absent")
            digit = (oid >> (7 * level)) & 127
            ptr = b[32 * digit:32 * digit + 32]
            if level == 0:
                break
            level -= 1
        n = self.img.follow(ptr, 3, 0)
        if n is None:
            raise ValueError(f"objet {oid} absent")
        (owner,) = struct.unpack_from("<Q", n, 8)
        if owner != oid:
            raise ValueError(f"nœud de {owner} à la place de {oid}")
        return n

    def extent_bytes(self, e):
        _logical, length, _flags, phys, _birth, s = struct.unpack_from("<IHHQQQ", e, 0)
        data = b"".join(self.img.block(phys + i) for i in range(length))
        if crc32c(data) & 0xFFFFFFFF != s:
            raise ValueError(f"somme fausse de l'étendue au bloc {phys}")
        return _logical, data

    def extents(self, ptr, level):
        b = self.img.follow(ptr, 4, level)
        (count,) = struct.unpack_from("<I", b, 4)
        if level == 0:
            for i in range(count):
                yield b[32 + 32 * i:64 + 32 * i]
        else:
            for i in range(count):
                at = 32 + 40 * i
                yield from self.extents(b[at + 8:at + 40], level - 1)

    def content(self, n):
        storage = n[33]
        (size,) = struct.unpack_from("<Q", n, 40)
        if storage == 0:
            return bytes(n[96:96 + size])
        if storage == 1:
            (count,) = struct.unpack_from("<I", n, 4)
            exts = [n[96 + 32 * i:128 + 32 * i] for i in range(count)]
        elif storage == 2:
            exts = list(self.extents(n[96:128], n[96 + 25]))
        else:
            raise ValueError("rangement inattendu pour un fichier")
        out = bytearray(size)
        for e in exts:
            logical, data = self.extent_bytes(e)
            start = logical * BS
            end = min(start + len(data), size)
            out[start:end] = data[:end - start]
        return bytes(out)

    def entries(self, ptr, level):
        b = self.img.follow(ptr, 5, level)
        (count,) = struct.unpack_from("<I", b, 4)
        at = 32
        for _ in range(count):
            if level == 0:
                oid, kind, ln = struct.unpack_from("<QBB", b, at)
                yield b[at + 10:at + 10 + ln], oid, kind
                at += 10 + ln
            else:
                ln = b[at]
                child = b[at + 1 + ln:at + 33 + ln]
                yield from self.entries(child, level - 1)
                at += 33 + ln

    def listing(self):
        lines = []

        def walk(prefix, oid):
            n = self.node(oid)
            if n[32] != 2 or n[33] != 3:
                raise ValueError(f"objet {oid} n'est pas un dossier")
            root = n[96:128]
            if struct.unpack_from("<Q", root, 0)[0] == 0:
                return
            for name, child, kind in self.entries(root, root[25]):
                path = prefix + name.decode("utf-8", "replace")
                cn = self.node(child)
                (size,) = struct.unpack_from("<Q", cn, 40)
                if kind == 2:
                    lines.append(f"{path}/\td\t{size}\t-")
                    walk(path + "/", child)
                else:
                    lines.append(f"{path}\tf\t{size}\t{crc32c(self.content(cn)):08x}")

        walk("", 2)
        return "".join(line + "\n" for line in lines)


def main():
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    with open(sys.argv[1], "rb") as f:
        raw = f.read()
    sys.stdout.write(Volume(raw).listing())
    return 0


if __name__ == "__main__":
    sys.exit(main())
