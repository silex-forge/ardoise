#!/usr/bin/env python3
"""Lecteur indépendant du format Ardoise v2, écrit d'après la seule
spécification (docs/design/conception.md, section 5), sans rien partager
avec le code Rust. Il applique chaque règle de la section 5 à tout ce qu'il
lit (superbloc, table des objets, nœuds, arbres, étendues, noms) et imprime
la liste d'un volume au format des vecteurs
(`chemin<TAB>genre<TAB>taille<TAB>crc32c`).

`check.sh` exige qu'elle égale `tests/vecteurs/reference.txt`, puis le fait
lire un corpus d'images mutées (`ardoise-corpus`) : sur chacune, une liste
rendue ici doit égaler celle d'Ardoise, et un volume qu'Ardoise déclare
sain doit être lu ici à l'identique. Deux lectures écrites séparément qui
s'accordent, y compris sur ce qu'elles refusent : la spécification dit ce
que le code fait.

Chiffrement au repos (0.19.0, conception 5.13) : sous la fonction
incompatible 0, un fichier peut porter le drapeau ENCRYPTED et son nonce
d'objet ; ses données en ligne gardent 40 octets de sceau, ses étendues en
font 72 (nonce et étiquette). Sans clé, ce lecteur vérifie la forme et les
sommes du chiffré, et liste le fichier avec `chiffre` à la place de la
somme du contenu ; comme Ardoise verrouillé, il ne lit rien au-delà de
leur nœud.

En clair dans un domaine qui chiffre (0.21.8) : sur un volume chiffré, un
fichier sans nonce n'est lu que si l'enregistrement de son domaine, relu
dans la table des domaines (objet 1) et vérifié, ne chiffre pas ; un
domaine hors de la table est refusé. C'est la règle du lecteur d'Ardoise
verrouillé : un fichier repassé « en clair » hors ligne n'est pas rendu.

Noms chiffrés (0.21.0) : un dossier peut aussi porter le drapeau et son
nonce ; ses entrées portent alors des noms scellés (88 à 312 octets, par
pas de 32). Sans clé, ce lecteur vérifie leur forme, leur ordre et leur
nombre, liste le dossier avec `chiffre` et ne descend pas dedans.

Usage : outils/lire.py IMAGE | outils/lire.py --corpus DOSSIER
Sortie : 0 liste imprimée ; 1 volume refusé (règle enfreinte) ; 3 format
non pris en charge (version ou fonction incompatible inconnue) ; 4 lecture
plafonnée (fichier annoncé plus grand que le volume) ; 2 usage.
"""

import struct
import sys

BS = 4096
VERSION = 2
KNOWN_INCOMPAT = 3  # bit 0 : chiffrement (0.19.0) ; bit 1 : dates (0.20.0)
INCOMPAT_DATES = 2
INCOMPAT_ENCRYPTED = 1
DOMAIN_SIZE = 128  # un enregistrement de la table des domaines (5.11)
F_ENCRYPTED, F_DATED = 1, 2
RADIX = 127
HEADER = 32
MIN_BLOCKS = 64
MAX_BLOCKS = 1 << 40
ID_LIMIT = 1 << 48
FIRST_USER = 16
BITMAP_BITS = 32512
MAX_INLINE = 3072
MAX_NODE_EXTENTS = 96
SEAL = 40  # nonce (24) et étiquette (16)
SEALED_EXTENT = 72
MAX_FILE_BLOCKS = 1 << 32
MAX_DIR_ENTRIES = 65536
LEAF_EXTENTS = 127
LEAF_EXTENTS_SEALED = 56
INNER_EXTENTS = 101
# Genres de blocs (5.3) et d'objets (5.9).
K_TABLE, K_NODE, K_EXT, K_DIR, K_MAP, K_BITS = 2, 3, 4, 5, 6, 7
O_FILE, O_DIR, O_DOMAINS, O_KEYS = 1, 2, 3, 4


def max_inline(sealed):
    return MAX_INLINE - SEAL if sealed else MAX_INLINE


def ext_size(sealed):
    return SEALED_EXTENT if sealed else 32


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


class Refused(ValueError):
    """Une règle de la section 5 est enfreinte."""


class Unsupported(ValueError):
    """Volume d'un format plus récent : refusé en entier, sans repli."""


class WorkLimit(ValueError):
    """Lecture plafonnée : un fichier annoncé plus grand que le volume n'est
    pas lu en mémoire (il peut être sain, s'il est creux)."""


def need(cond, why):
    if not cond:
        raise Refused(why)


def u16(b, at):
    return struct.unpack_from("<H", b, at)[0]


def u32(b, at):
    return struct.unpack_from("<I", b, at)[0]


def u64(b, at):
    return struct.unpack_from("<Q", b, at)[0]


def zeros(b, start, end, why):
    need(not any(b[start:end]), why)


def sum64(b, at):
    """Somme de 64 bits (5.1) : CRC32C dans les 32 bits bas, hauts nuls."""
    need(u32(b, at + 4) == 0, "somme : 32 bits hauts non nuls")
    return u32(b, at)


def pointer(raw):
    """Pointeur (5.5) : None pour le pointeur nul, sinon
    (bloc, naissance, somme, genre, niveau), bien formé."""
    if not any(raw):
        return None
    blk, birth = u64(raw, 0), u64(raw, 8)
    s = sum64(raw, 16)
    k, lv = raw[24], raw[25]
    zeros(raw, 26, 32, "pointeur : réservé non nul")
    need(blk != 0, "pointeur : bloc 0")
    need(2 <= k <= 7, "pointeur : genre inconnu")
    return blk, birth, s, k, lv


def extent(raw, sealed=False):
    """Étendue (5.8), bien formée : (logique, longueur, physique,
    naissance, somme). Scellée (5.13), elle porte le drapeau 1 et 40
    octets de plus, que seule la clé vérifie."""
    logical, length, flags = u32(raw, 0), u16(raw, 4), u16(raw, 6)
    phys, birth = u64(raw, 8), u64(raw, 16)
    s = sum64(raw, 24)
    need(1 <= length <= 16 and flags == (1 if sealed else 0), "étendue mal formée")
    need(len(raw) == ext_size(sealed), "étendue : taille")
    return logical, length, phys, birth, s


def valid_sealed_name(name):
    # Empreinte (16), nonce (24), nom bourré à un multiple de 32 (32 à
    # 256), étiquette (16).
    return 88 <= len(name) <= 312 and (len(name) - 56) % 32 == 0


def valid_name(name):
    if not 1 <= len(name) <= 255 or name in (b".", b".."):
        return False
    if b"/" in name or b"\0" in name:
        return False
    try:
        name.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return True


def where(total, pos):
    """(case, miroir) attendus à la position `pos` d'un volume de `total`
    blocs, ou None (5.2)."""
    return {0: (0, 0), 1: (1, 0), total - 2: (0, 1), total - 1: (1, 1)}.get(pos)


class Image:
    def __init__(self, raw):
        if len(raw) % BS:
            raise Refused("taille non multiple du bloc")
        self.raw = raw
        self.partition = len(raw) // BS

    def block(self, i):
        need(0 <= i < self.n, f"bloc {i} hors du volume")
        return self.raw[i * BS:(i + 1) * BS]

    # -- Superbloc (5.4) ------------------------------------------------

    def copy(self, pos):
        """Copie valide à `pos` : (génération, total, octets), ou None."""
        if pos >= self.partition:
            return None
        b = self.raw[pos * BS:(pos + 1) * BS]
        try:
            return self._copy(b, pos)
        except Refused:
            return None

    def _copy(self, b, pos):
        need(u32(b, 4092) == 0 and u32(b, 4088) == crc32c(b[:4088]), "somme")
        need(b[:8] == b"ARDOISE\0", "signature")
        incompat = u32(b, 20)
        if u16(b, 8) != VERSION or incompat & ~KNOWN_INCOMPAT:
            # Somme juste et signature : un logiciel plus récent l'a écrite ;
            # refuser tout le volume, sans repli (5.4, étape 3).
            raise Unsupported(f"format {u16(b, 8)}, fonctions {incompat:#x} au bloc {pos}")
        need(b[10] == 1, "algorithme")
        slot, mirror = b[11], b[12]
        need(b[13] == 1, "copies des métadonnées")
        zeros(b, 14, 16, "réservé")
        need(u32(b, 16) == BS, "taille de bloc")
        total, gen = u64(b, 32), u64(b, 40)
        table, smap = pointer(b[64:96]), pointer(b[96:128])
        next_object, reserved, used = u64(b, 128), u64(b, 144), u64(b, 152)
        zeros(b, 160, 4088, "réservé")
        need(total <= self.partition, "volume plus grand que la partition")
        need(gen != 0, "génération 0")
        exp = where(total, pos)
        need(exp is not None and slot <= 1 and slot == gen % 2 and slot == exp[0], "case")
        need(mirror <= 1 and mirror == exp[1], "copie")
        need(table is not None and smap is not None, "pointeur racine nul")
        need(MIN_BLOCKS <= total <= MAX_BLOCKS, "taille du volume")
        need(reserved <= total // 2, "réserve")
        need(used <= total, "blocs utilisés")
        need(table[4] < 7, "table trop haute")
        self.check_pointer(table, K_TABLE, table[4], total, gen)
        need(FIRST_USER <= next_object <= min(ID_LIMIT, RADIX ** (table[4] + 1)),
             "prochain identifiant")
        need(smap[4] < 7 and RADIX ** (smap[4] + 1) * BITMAP_BITS >= total, "carte trop basse")
        self.check_pointer(smap, K_MAP, smap[4], total, gen)
        return gen, total, b

    def superblock(self):
        found = [c for c in (self.copy(0), self.copy(1)) if c]
        totals = []
        for c in found:
            if c[1] not in totals:
                totals.append(c[1])
        for t in totals or [self.partition]:
            for pos in (t - 2, t - 1):
                if pos > 1:
                    c = self.copy(pos)
                    if c:
                        found.append(c)
        need(found, "aucun superbloc valide")
        # Plus haute génération ; à égalité, la première lue (primaires).
        best = found[0]
        for c in found[1:]:
            if c[0] > best[0]:
                best = c
        self.gen, self.n, sb = best
        return sb

    # -- Pointeurs et en-têtes (5.5, 5.6) --------------------------------

    def check_pointer(self, p, kind, level, total=None, gen=None):
        total = self.n if total is None else total
        gen = self.gen if gen is None else gen
        blk, birth, _s, k, lv = p
        need(2 <= blk < total - 2, f"pointeur hors du volume : {blk}")
        need(1 <= birth <= gen, f"naissance {birth} hors de 1..{gen}")
        need(k == kind, f"genre {k} au lieu de {kind}")
        need(lv == level, f"niveau {lv} au lieu de {level}")

    def follow(self, p, kind, level, owner):
        """Bloc désigné par `p` (non nul), vérifié : pointeur, somme, en-tête
        d'accord avec le pointeur et avec `owner` (objet ou position).
        Rend (bloc, naissance, nombre d'entrées)."""
        self.check_pointer(p, kind, level)
        blk, birth, s, _k, _lv = p
        b = self.block(blk)
        need(crc32c(b) == s, f"somme fausse au bloc {blk}")
        need(2 <= b[0] <= 7, "en-tête : genre inconnu")
        zeros(b, 2, 4, "en-tête : réservé")
        zeros(b, 24, 32, "en-tête : réservé")
        need((b[0], b[1], u64(b, 8), u64(b, 16)) == (kind, level, owner, birth),
             f"en-tête faux au bloc {blk}")
        return b, birth, u32(b, 4)

    def extent_in_volume(self, e):
        _l, length, phys, birth, _s = e
        need(2 <= phys and phys + length <= self.n - 2, "étendue hors du volume")
        need(1 <= birth <= self.gen, "étendue : naissance")


class Volume:
    def __init__(self, raw):
        self.img = Image(raw)
        sb = self.img.superblock()
        self.table = pointer(sb[64:96])
        self.next_object = u64(sb, 128)
        # Fonction des dates (0.20.0) : seule à rendre valide un nœud daté.
        self.dates = u32(sb, 20) & INCOMPAT_DATES != 0
        # Volume chiffré (0.19.0) : un fichier sans nonce n'y est lu que si
        # son domaine ne chiffre pas (0.21.8).
        self.encrypted = u32(sb, 20) & INCOMPAT_ENCRYPTED != 0

    # -- Table des objets (5.7) -------------------------------------------

    def radix(self, p, kind, level, position):
        """Bloc de radix vérifié en entier : en-tête, chaque entrée."""
        b, birth, count = self.img.follow(p, kind, level, position)
        child = kind if level > 0 else {K_TABLE: K_NODE, K_MAP: K_BITS}[kind]
        entries = []
        for i in range(RADIX):
            e = pointer(b[HEADER + 32 * i:HEADER + 32 * i + 32])
            if e is not None:
                need(e[3] == child, "radix : genre d'entrée")
                need(e[4] == (level - 1 if level > 0 else 0), "radix : niveau d'entrée")
                need(e[1] <= birth, "radix : entrée plus jeune que son bloc")
            entries.append(e)
        n = sum(1 for e in entries if e is not None)
        need(n >= 1 and n == count, "radix : nombre d'entrées")
        return entries

    def node(self, oid):
        """Nœud de l'objet `oid` (≥ 16, ou 2), vérifié (5.9)."""
        need(oid in (1, 2) or FIRST_USER <= oid < ID_LIMIT, f"identifiant {oid} réservé")
        need(0 < oid < self.next_object, f"objet {oid} au-delà du prochain identifiant")
        p, level, base = self.table, self.table[4], 0
        need(oid < RADIX ** (level + 1), f"objet {oid} hors de la table")
        while True:
            entries = self.radix(p, K_TABLE, level, base)
            unit = RADIX ** level
            digit = (oid // unit) % RADIX
            p = entries[digit]
            need(p is not None, f"objet {oid} absent")
            base += digit * unit
            if level == 0:
                break
            level -= 1
        b, birth, count = self.img.follow(p, K_NODE, 0, oid)
        return self.decode_node(oid, b, birth, count)

    def decode_node(self, oid, b, gen, count):
        kind, storage = b[32], b[33]
        need(kind in (O_FILE, O_DIR, O_DOMAINS, O_KEYS), "genre d'objet")
        flags = u16(b, 34)
        need(flags & ~(F_ENCRYPTED | F_DATED) == 0, "drapeaux")
        sealed = flags & F_ENCRYPTED != 0
        dated = flags & F_DATED != 0
        # Un nœud daté sur un volume qui ne le dit pas : refusé (0.20.0).
        need(not dated or self.dates, "dates sans la fonction")
        domain, size = u32(b, 36), u64(b, 40)
        created, modified, parent, blocks = u64(b, 48), u64(b, 56), u64(b, 64), u64(b, 72)
        if sealed:
            # Fichier (contenu) ou dossier (noms), sous un nonce d'objet
            # non nul (0.21.0 pour le dossier).
            need(kind in (O_FILE, O_DIR) and any(b[80:96]), "drapeaux")
        else:
            zeros(b, 80, 96, "réservé (nonce)")
        zeros(b, 3168, BS, "réservé")
        pay = b[96:3168]
        stride = ext_size(sealed)
        if storage == 0:
            need(count == 0 and size <= max_inline(sealed), "en ligne : taille")
            stored = size + (SEAL if sealed else 0)
            zeros(pay, stored, len(pay), "en ligne : reste non nul")
            content = ("inline", bytes(pay[:stored]))
        elif storage == 1:
            need(count <= (MAX_NODE_EXTENTS * 32) // stride, "liste : nombre")
            exts = [extent(pay[stride * i:stride * (i + 1)], sealed) for i in range(count)]
            zeros(pay, stride * count, len(pay), "liste : reste non nul")
            content = ("list", exts)
        elif storage in (2, 3):
            need(count == 0, "arbre : nombre")
            root = pointer(pay[:32])
            zeros(pay, 32, len(pay), "arbre : reste non nul")
            need(storage == 3 or root is not None, "arbre d'étendues sans racine")
            content = ("tree" if storage == 2 else "dir", root)
        else:
            raise Refused("rangement inconnu")
        # Identité et place (5.9, 5.11).
        if oid == 2:
            need(kind == O_DIR and domain == 0 and parent == 0, "racine")
        elif oid == 1:
            need(kind == O_DOMAINS and domain == 0 and parent == 0, "table des domaines")
            need(size != 0 and size % DOMAIN_SIZE == 0, "table des domaines : taille")
        else:
            need(kind not in (O_DOMAINS, O_KEYS), "genre table hors des objets 1 et 4")
            need(parent != oid and (parent == 2 or FIRST_USER <= parent < ID_LIMIT), "parent")
        # Heures UTC d'un nœud daté : sans ordre imposé, une horloge
        # recule ; un nœud d'avant les dates garde l'ancienne règle.
        need(dated or modified >= created, "heures")
        need(blocks != 0, "blocs comptés nuls")
        is_dir = kind == O_DIR
        need(is_dir == (content[0] == "dir"), "rangement et genre")
        nblocks = (size + BS - 1) // BS
        if not is_dir:
            need(nblocks <= MAX_FILE_BLOCKS, "fichier trop grand")
        if content[0] == "list":
            need(all(e[3] <= gen for e in content[1]), "étendue plus jeune que son nœud")
        elif content[0] != "inline" and content[1] is not None:
            need(content[1][1] <= gen, "racine plus jeune que son nœud")
        if content[0] == "list":
            need(size > max_inline(sealed), "liste : taille")
            end = 0
            for e in content[1]:
                need(e[0] >= end, "étendues qui se chevauchent")
                end = e[0] + e[1]
                need(end <= nblocks, "étendue au-delà de la taille")
        elif content[0] == "tree":
            need(size > max_inline(sealed), "arbre : taille")
            need(content[1][3] == K_EXT and content[1][4] < 8, "racine d'arbre d'étendues")
        elif content[0] == "dir":
            need(size <= MAX_DIR_ENTRIES and (content[1] is None) == (size == 0),
                 "dossier : taille")
            if content[1] is not None:
                need(content[1][3] == K_DIR and content[1][4] < 8, "racine d'arbre de dossier")
        return {"kind": kind, "size": size, "parent": parent, "content": content,
                "nblocks": nblocks, "sealed": sealed, "domain": domain}

    def domain_encrypts(self, index):
        """L'enregistrement du domaine `index` (5.11), vérifié : chiffre-t-il
        ses fichiers ? Un domaine hors de la table est refusé."""
        n = self.node(1)
        need((index + 1) * DOMAIN_SIZE <= n["size"], f"domaine {index} hors de la table")
        rec = self.content(1, n)[index * DOMAIN_SIZE:(index + 1) * DOMAIN_SIZE]
        limit, usage = u64(rec, 0), u64(rec, 8)
        kind, cipher, version = rec[32], rec[33], u32(rec, 36)
        need(kind <= 4, "domaine : genre")
        zeros(rec, 34, 36, "domaine : réservé")
        need(cipher == 1 or (cipher == 0 and version == 0), "domaine : chiffrement")
        objects_limit, objects = u64(rec, 40), u64(rec, 48)
        zeros(rec, 56, DOMAIN_SIZE, "domaine : réservé")
        need(usage <= limit and objects <= objects_limit, "domaine au-delà de sa limite")
        return cipher != 0

    # -- Arbres B+ (5.10) ---------------------------------------------------

    def tree_node(self, p, kind, level, oid):
        need(level < 8, "arbre trop profond")
        b, birth, count = self.img.follow(p, kind, level, oid)
        need(count >= 1, "nœud vide")
        return b, birth, count

    @staticmethod
    def check_keys(keys, lower, upper, exact):
        for a, c in zip(keys, keys[1:]):
            need(a < c, "clés désordonnées")
        need(keys[0] >= lower and (not exact or keys[0] == lower), "clé hors bornes")
        need(upper is None or keys[-1] < upper, "clé hors bornes")

    def extents(self, p, level, oid, bounds, limit, out, sealed=False):
        lower, upper, exact = bounds
        b, birth, count = self.tree_node(p, K_EXT, level, oid)
        if level == 0:
            stride = ext_size(sealed)
            need(count <= (LEAF_EXTENTS_SEALED if sealed else LEAF_EXTENTS),
                 "feuille d'étendues pleine")
            exts = [extent(b[32 + stride * i:32 + stride * (i + 1)], sealed)
                    for i in range(count)]
            zeros(b, 32 + stride * count, BS, "feuille : reste non nul")
            need(all(e[3] <= birth for e in exts), "étendue plus jeune que sa feuille")
            end = 0
            for e in exts:
                need(e[0] >= end, "étendues qui se chevauchent")
                end = e[0] + e[1]
            self.check_keys([e[0] for e in exts], lower, upper, exact)
            hi = min(upper if upper is not None else 1 << 64, limit)
            for e in exts:
                need(e[0] + e[1] <= hi, "étendue au-delà de la taille")
                self.img.extent_in_volume(e)
            out.extend(exts)
            return
        need(2 <= count <= INNER_EXTENTS, "nœud interne d'étendues : nombre")
        items = []
        for i in range(count):
            at = 32 + 40 * i
            zeros(b, at + 4, at + 8, "réservé")
            child = pointer(b[at + 8:at + 40])
            need(child is not None, "enfant nul")
            need(child[3] == K_EXT and child[4] == level - 1 and child[1] <= birth, "enfant")
            items.append((u32(b, at), child))
        zeros(b, 32 + 40 * count, BS, "interne : reste non nul")
        keys = [k for k, _ in items]
        self.check_keys(keys, lower, upper, exact)
        for i, (k, child) in enumerate(items):
            up = keys[i + 1] if i + 1 < len(keys) else upper
            self.extents(child, level - 1, oid, (k, up, True), limit, out, sealed)

    def entries(self, p, level, oid, bounds, out, sealed=False):
        lower, upper, exact = bounds
        b, birth, count = self.tree_node(p, K_DIR, level, oid)
        at = 32
        items = []
        for _ in range(count):
            if level == 0:
                need(at + 11 <= BS, "entrée hors du bloc")
                child, kind, ln = u64(b, at), b[at + 8], u16(b, at + 9)
                need(at + 11 + ln <= BS, "entrée hors du bloc")
                name = bytes(b[at + 11:at + 11 + ln])
                need(FIRST_USER <= child < ID_LIMIT, "entrée : objet")
                need(kind in (O_FILE, O_DIR), "entrée : genre")
                items.append((name, child, kind))
                at += 11 + ln
            else:
                need(at + 2 <= BS, "entrée hors du bloc")
                ln = u16(b, at)
                need(at + 34 + ln <= BS, "entrée hors du bloc")
                name = bytes(b[at + 2:at + 2 + ln])
                sub = pointer(b[at + 2 + ln:at + 34 + ln])
                need(sub is not None, "enfant nul")
                need(sub[3] == K_DIR and sub[4] == level - 1 and sub[1] <= birth, "enfant")
                items.append((name, sub, None))
                at += 34 + ln
        zeros(b, at, BS, "nœud de dossier : reste non nul")
        need(level == 0 or count >= 2, "nœud interne de dossier : nombre")
        valid = valid_sealed_name if sealed else valid_name
        need(all(valid(n) for n, _, _ in items), "nom invalide")
        keys = [n for n, _, _ in items]
        self.check_keys(keys, lower, upper, exact)
        if level == 0:
            out.extend(items)
            return
        for i, (k, sub, _) in enumerate(items):
            up = keys[i + 1] if i + 1 < len(keys) else upper
            self.entries(sub, level - 1, oid, (k, up, True), out, sealed)

    # -- Contenus ----------------------------------------------------------

    def extent_bytes(self, e):
        logical, length, phys, _birth, s = e
        self.img.extent_in_volume(e)
        data = b"".join(self.img.block(phys + i) for i in range(length))
        need(crc32c(data) == s, f"somme fausse de l'étendue au bloc {phys}")
        return logical, data

    def content(self, oid, n):
        if n["size"] > self.img.n * BS:
            raise WorkLimit(f"objet {oid} : {n['size']} octets")
        kind, c = n["content"]
        # Scellé et sans clé : rien au-delà du nœud ne se lit, comme pour
        # Ardoise verrouillé.
        if n["sealed"]:
            return None if n["size"] else b""
        # En clair dans un domaine qui chiffre : falsifié hors ligne, rien
        # n'en est rendu (0.21.8 ; Ardoise le refuse à la première lecture,
        # donc pas pour un fichier vide). La table des domaines, elle, est
        # toujours en clair.
        if (self.encrypted and oid >= FIRST_USER and n["kind"] == O_FILE and n["size"]):
            need(not self.domain_encrypts(n["domain"]),
                 f"objet {oid} en clair dans un domaine qui chiffre")
        if kind == "inline":
            return c
        if kind == "list":
            exts = c
        else:
            exts = []
            self.extents(c, c[4], oid, (0, None, False), n["nblocks"], exts)
        out = bytearray(n["size"])
        for e in exts:
            logical, data = self.extent_bytes(e)
            start = logical * BS
            end = min(start + len(data), n["size"])
            out[start:end] = data[:end - start]
        return bytes(out)

    def listing(self):
        lines = []

        def walk(prefix, oid, n):
            root = n["content"][1]
            if root is None:
                return
            items = []
            self.entries(root, root[4], oid, (b"", None, False), items, n["sealed"])
            need(len(items) == n["size"], "dossier : nombre d'entrées")
            for name, child, kind in items:
                path = prefix + name.decode("utf-8")
                cn = self.node(child)
                need(cn["kind"] == kind, f"genre de {child} contredit par son entrée")
                # Le parent de l'objet est le dossier qui le désigne (5.15) :
                # aucun cycle, aucun objet atteint deux fois.
                need(cn["parent"] == oid, f"parent de {child}")
                if kind == O_DIR and cn["sealed"]:
                    # Noms scellés et sans clé : la forme, l'ordre et le
                    # nombre se vérifient, le dossier se liste sans ses
                    # entrées, comme Ardoise verrouillé.
                    sub = cn["content"][1]
                    seen = []
                    if sub is not None:
                        self.entries(sub, sub[4], child, (b"", None, False), seen, True)
                    need(len(seen) == cn["size"], "dossier : nombre d'entrées")
                    lines.append(f"{path}/\td\t{cn['size']}\tchiffre")
                elif kind == O_DIR:
                    lines.append(f"{path}/\td\t{cn['size']}\t-")
                    walk(path + "/", child, cn)
                else:
                    data = self.content(child, cn)
                    crc = "chiffre" if data is None else f"{crc32c(data):08x}"
                    lines.append(f"{path}\tf\t{cn['size']}\t{crc}")

        walk("", 2, self.node(2))
        return "".join(line + "\n" for line in lines)


def read(raw):
    """(code, liste ou motif) : 0 liste, 1 refusé, 3 non pris en charge,
    4 lecture plafonnée."""
    try:
        return 0, Volume(raw).listing()
    except Unsupported as e:
        return 3, str(e)
    except WorkLimit as e:
        return 4, str(e)
    except (Refused, struct.error, IndexError, KeyError, RecursionError) as e:
        return 1, f"{type(e).__name__} : {e}"


def slurp(path, limit, mode="rb"):
    """Lit un fichier ordinaire (ni lien, ni périphérique, ni tube) d'au
    plus `limit` octets ; refuse le reste au lieu de lire sans fin."""
    import os
    import stat
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode) or st.st_size > limit:
        raise SystemExit(f"{path} : pas un fichier ordinaire d'au plus {limit} octets")
    with open(path, mode) as f:
        data = f.read(limit + 1)
    if len(data) > limit:
        raise SystemExit(f"{path} : plus de {limit} octets")
    return data


def corpus(path):
    """Compare ce lecteur aux verdicts d'Ardoise sur un corpus
    (`ardoise-corpus`). Règles : une liste rendue ici égale celle
    d'Ardoise (ce lecteur n'est jamais plus indulgent) ; un volume sain
    selon `check` est lu ici à l'identique ; un format non pris en charge
    l'est des deux côtés."""
    import os
    names = sorted(n[:-4] for n in os.listdir(path) if n.endswith(".img"))
    faults = 0
    tally = {}
    for name in names:
        raw = slurp(os.path.join(path, name + ".img"), 64 << 20)
        text = slurp(os.path.join(path, name + ".txt"), 16 << 20).decode("utf-8")
        verdict, sound, rust = text.split("\n", 2)
        code, out = read(raw)
        tally[(verdict, code)] = tally.get((verdict, code), 0) + 1
        bad = None
        if verdict == "budget" or code == 4:
            continue
        if code == 0 and (verdict != "liste" or out != rust):
            bad = "liste rendue ici, pas par Ardoise (ou différente)"
        elif sound == "sain" and (code != 0 or out != rust):
            bad = f"volume sain refusé ici : {out}"
        elif (verdict == "format") != (code == 3):
            bad = f"désaccord sur le format : {out}"
        if bad:
            faults += 1
            print(f"{name} : {bad} (Ardoise : {verdict}, {sound})", file=sys.stderr)
    summary = ", ".join(f"{v}/{c}: {n}" for (v, c), n in sorted(tally.items()))
    print(f"corpus : {len(names)} images, {faults} désaccords ({summary})")
    return 1 if faults else 0


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--corpus":
        return corpus(sys.argv[2])
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    raw = slurp(sys.argv[1], 1 << 30)
    code, out = read(raw)
    if code == 0:
        sys.stdout.write(out)
    else:
        print(f"refusé : {out}", file=sys.stderr)
    return code


if __name__ == "__main__":
    sys.exit(main())
