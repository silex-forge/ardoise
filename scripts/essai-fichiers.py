#!/usr/bin/env python3
"""Scénario QEMU du service de fichiers : sur Basalte, `ardoised` sert un
client isolé, le témoin, qui tient la place de l'explorateur.

Usage : essai-fichiers.py <partition de démarrage> <dossier de travail>
        [fichiers|mort|disque|disque-mort|disque-panique|disque-sale|disque-superbloc|
         disque-inodes|partition|partition-etrangere|partition-autre-type|prive|chiffre]

La partition vient de `scripts/services.sh fichiers` (avec
`ardoised/essai-mort` pour la variante `mort`). Le témoin écrit dans le
journal du noyau, relu ici sur le port série, ce qu'il voit.

Ce que cela prouve : dans un processus de Basalte qui ne reçoit que son
point de réception, Ardoise formate un volume en mémoire, le monte en
écriture et sert par messages un autre processus, qui liste son
sous-arbre, lit le fichier d'accueil, crée un fichier, y écrit 1 000
octets, les relit à l'identique, le renomme, le supprime, valide, et ne
peut rien nommer hors de son sous-arbre. Variante `mort` : le service
meurt sur une demande convenue, son superviseur le relance, et le témoin
constate que sa poignée d'avant est refusée et que le volume, en mémoire,
est neuf.

Variantes du disque (partition de `scripts/services.sh disque`, de
`disque-mort` pour `disque-mort`, de `disque-panique` pour
`disque-panique`, de `disque-hostile` pour `disque-inodes`) :
la machine reçoit un disque NVMe (`-device nvme`), une image à table GPT et
partition ext4 de `mke2fs`. Le pilote NVMe de Quartz le lit, son relais le
sert en lecture seule, et `ext4d`, qui ne reçoit que son point de réception
et le droit d'appeler ce relais, y trouve la partition, la monte et la sert
au témoin par le protocole de fichiers. `disque-sale` : journal à rejouer,
volume refusé pour de bon, rien de servi. `disque-mort` : le pilote meurt
pendant une lecture d'`ext4d`, son superviseur le relance, la lecture
aboutit. `disque-panique` : `ext4d` panique une fois monté, sa fenêtre
tenue par le relais ; son superviseur l'apprend et le relance, le relancé
sert. `disque-superbloc` : superbloc absurde, volume refusé.
`disque-inodes` : chaque objet ment sur sa taille ou ses étendues ; le
témoin demande tout deux fois, reçoit des réponses ou des refus typés, le
service ne tombe pas. Après chaque variante, l'image du disque est comparée
à l'octet à ce qu'elle était.

Variantes de la partition (partition de `scripts/services.sh partition`) :
la machine reçoit un disque NVMe d'octets quelconques, à table GPT faite
par `sfdisk`, où la partition d'essai de Silex (`silex-essai`, son type et
son identifiant unique) est entre deux voisines. Le pilote NVMe de Quartz,
construit avec `ecriture`, n'est appelé que par son relais d'écriture
(`quartz-partd`), qui ne sert que cette partition, en blocs relatifs ;
`ardoised`, construit avec `partition`, ne reçoit que ce relais.
`partition` : quatre démarrages sur le même disque. Le premier trouve la
partition vierge, la formate ; le témoin y écrit `persistant.txt`, valide
et éteint la machine (ACPI). Le deuxième monte le volume, relit le fichier
à l'octet, puis remplace `rafale.bin` tour après tour : la machine est
tuée au milieu des écritures (coupure de courant). Le troisième remonte,
relit les deux fichiers, entiers, au tour dit ou au suivant, et est tué à
son tour ; le quatrième relit encore. Puis, sur l'hôte, `ardoise check` et
`ardoise cat` sur la partition extraite. `partition-etrangere` : la
partition d'essai porte un volume ext4 : refusée, sans une écriture.
`partition-autre-type` : le bon identifiant, le type de Linux : le relais
n'accorde rien, `ardoised` refuse. Après chaque variante, tout ce qui est
hors de la partition est comparé à l'octet à ce qu'il était (et, pour les
refus, la partition aussi).

`chiffre` (partition de `scripts/services.sh chiffre`) : le chiffrement
au repos, deux démarrages sur une partition vierge. Le témoin, client
`prive` et client des clés, active le chiffrement : la partition est
reformatée (chaque bloc remis à zéro), l'admission refaite ; il écrit
dans son dossier privé, chiffré, un fichier en ligne et un fichier
d'étendues, et éteint. Au second démarrage, verrouillé, la lecture et une
mauvaise phrase sont refusées ; la phrase ouvre, les fichiers sont relus,
la phrase est changée. Sur l'hôte : `ardoise check` sain, ni les deux
fichiers, ni les phrases, ni l'accueil du volume d'avant dans l'image ;
`ardoise cat --phrase` relit les deux fichiers avec la nouvelle phrase,
et sans phrase les refuse.

Ce que cela ne prouve pas : un disque réel (QEMU ne ment pas, et le pilote
NVMe de Quartz n'a tourné sur aucune machine), que le cache d'un vrai
disque soit vidé sur son support quand on le lui demande (QEMU ne le laisse
pas voir), deux clients à la fois.

Commande lourde (QEMU) : sur une machine partagée, à lancer sous un plafond
de mémoire.
"""
import os
import pathlib
import random
import re
import shutil
import subprocess
import sys
import time

OVMF = [
    ("/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
    ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
    ("/usr/share/edk2/ovmf/OVMF_CODE.fd", "/usr/share/edk2/ovmf/OVMF_VARS.fd"),
]
# Borne de tout le scénario, en secondes (ARDOISE_ESSAI_DELAI pour la changer).
DEADLINE_S = int(os.environ.get("ARDOISE_ESSAI_DELAI", "90"))
# Borne du journal relu : un service qui écrirait sans fin n'emplit rien.
LOG_MAX = 1 << 20


def firmware() -> tuple[str, str]:
    code, variables = os.environ.get("ARDOISE_OVMF_CODE"), os.environ.get("ARDOISE_OVMF_VARS")
    if code and variables:
        return code, variables
    for code, variables in OVMF:
        if os.path.isfile(code) and os.path.isfile(variables):
            return code, variables
    raise SystemExit("OVMF introuvable (ARDOISE_OVMF_CODE, ARDOISE_OVMF_VARS)")


class Machine:
    def __init__(self, esp: pathlib.Path, work: pathlib.Path, extra: tuple[str, ...] = ()):
        code, variables = firmware()
        work.mkdir(parents=True, exist_ok=True)
        self.serial = work / "serie.log"
        self.serial.write_bytes(b"")
        own_variables = work / "ovmf-vars.fd"
        shutil.copyfile(variables, own_variables)
        kvm = os.access("/dev/kvm", os.R_OK | os.W_OK) and not os.environ.get("ARDOISE_NO_KVM")
        cpu = ["-cpu", "host,la57=off", "-accel", "kvm"] if kvm else ["-cpu", "max,la57=off"]
        # Sous KVM, l'APIC local émulé par QEMU (`kernel-irqchip=split`) :
        # avec celui du noyau de l'hôte, un processeur virtuel endormi par
        # `hlt` n'est parfois plus réveillé à l'échéance de sa minuterie, et
        # la machine reste dans le menu du chargeur (constat de l'assemblage).
        machine = "q35,kernel-irqchip=split" if kvm else "q35"
        self.qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", machine, *cpu, "-m", "256M",
            "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
            "-drive", f"if=pflash,format=raw,file={own_variables}",
            "-drive", f"format=raw,file=fat:rw:{esp}",
            "-serial", f"file:{self.serial}",
            "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-no-reboot", "-display", "none", "-monitor", "none",
            "-netdev", "user,id=net0,restrict=on", "-device", "e1000e,netdev=net0,romfile=",
            *extra,
        ], stdin=subprocess.DEVNULL)
        self.end = time.monotonic() + DEADLINE_S
        # Lignes qui arrêtent l'attente : rien de bon ne viendra après.
        self.refused = ["FAILED", "panic"]

    def log(self) -> str:
        with open(self.serial, "rb") as file:
            return file.read(LOG_MAX).decode("utf-8", "replace")

    def expect(self, pattern: str, start: int = 0) -> re.Match:
        """Attend une ligne du journal après `start` ; rend ce qui l'a trouvée."""
        # Le noyau finit ses lignes par un retour chariot et un saut.
        expression = re.compile(pattern.replace("$", r"\r?$"), re.M)
        while time.monotonic() < self.end:
            found = expression.search(self.log(), start)
            if found:
                return found
            if self.qemu.poll() is not None:
                break
            if any(refused in self.log()[start:] for refused in self.refused):
                break
            time.sleep(0.05)
        raise SystemExit(f"attendu et jamais vu : {pattern}\n--- journal\n{self.log()[-3000:]}")

    def close(self) -> None:
        self.qemu.kill()
        self.qemu.wait()


HOME = [
    r"^witness: entry Bienvenue\.txt file \d+$",
    r"^witness: entry Documents directory 1$",
    r"^witness: entry Images directory 0$",
    r"^witness: listed 3 entries$",
]


ROOT = [
    r"^witness: entry bonjour\.txt file 13$",
    r"^witness: entry creux\.bin file 65539$",
    r"^witness: entry dossier directory 0$",
    r"^witness: entry lien link 11$",
    r"^witness: entry lost\+found directory 0$",
    r"^witness: listed 5 entries$",
]


# Variantes du disque : le disque NVMe que la machine reçoit, fabriqué par
# `scripts/images-ext4.sh` (table GPT, une partition ext4 de `mke2fs`).
DISKS = {
    "disque": "disque.img",
    "disque-mort": "disque.img",
    "disque-panique": "disque.img",
    "disque-sale": "disque-journal.img",
    "disque-superbloc": "disque-superbloc.img",
    "disque-inodes": "disque-inodes.img",
}


def disk_machine(esp: pathlib.Path, work: pathlib.Path, variant: str) -> tuple[Machine, pathlib.Path, bytes]:
    """La machine avec son disque NVMe : une copie de l'image d'essai, pour
    constater ensuite que rien n'y a écrit."""
    source = pathlib.Path(__file__).resolve().parent.parent / "target/ext4-images/disque" / DISKS[variant]
    work.mkdir(parents=True, exist_ok=True)
    image = work / "disque.img"
    shutil.copyfile(source, image)
    machine = Machine(esp, work, (
        "-drive", f"file={image},if=none,id=disque,format=raw",
        "-device", "nvme,serial=ardoise,drive=disque",
    ))
    return machine, image, source.read_bytes()


def disk(machine: Machine, variant: str) -> int:
    """`ext4d` lit le disque que sert Quartz (pilote NVMe, relais de lecture
    seule) : table GPT, partition ext4, racine listée et fichiers lus par le
    témoin. Variantes : `disque-mort` (le pilote NVMe meurt pendant une
    lecture), `disque-sale` (journal à rejouer : refusé), `disque-superbloc`
    et `disque-inodes` (volume hostile)."""
    machine.expect(r"^nvme: 8192 blocks of 512 bytes, 4 MiB, read-only$")
    if variant in ("disque-sale", "disque-superbloc"):
        machine.refused = ["panic", "witness: entry", "ext4: serving"]
        if variant == "disque-sale":
            machine.expect(r"^ext4: FAILED journal needs recovery, volume refused$")
        else:
            machine.expect(r"^ext4: FAILED (volume corrupted|not an ext4 volume)$")
        # Refus définitif : relancé, le service refuserait le même disque.
        machine.expect(r"^init: ext4 exited \(3\), not restarted$")
        log = machine.log()
        if log.count("ext4: FAILED") != 1:
            raise SystemExit(f"le service a été relancé\n{log[-3000:]}")
        for line in ("ext4: serving", "witness: entry", "witness: read", "panic", "crashed"):
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print(f"essai-fichiers ({variant}) : "
              + ("volume à journal à rejouer" if variant == "disque-sale"
                 else "volume au superbloc absurde")
              + " refusé pour de bon, rien de servi")
    elif variant == "disque-inodes":
        machine.refused = ["panic", "crashed", "ext4: FAILED", "witness: FAILED"]
        machine.expect(r"^ext4: ext4 volume of 3008 KiB, blocks of 1024, no checksums$")
        at = machine.expect(r"^ext4: serving, read-only$").end()
        found = machine.expect(
            r"^witness: hostile volume surveyed twice, (\d+) answers, (\d+) refusals each time$", at)
        machine.expect(r"^witness: done$", found.end())
        # Le volume ment : au moins un refus, et au moins la racine servie.
        if int(found[1]) < 3 or int(found[2]) < 1:
            raise SystemExit(f"{found[1]} réponses, {found[2]} refus : le volume n'a pas été parcouru")
        log = machine.log()
        for line in ("FAILED", "panic", "crashed", "restarting"):
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print(f"essai-fichiers ({variant}) : inodes absurdes, {found[1]} réponses et "
              f"{found[2]} refus typés à chaque passe, service toujours là")
    else:
        at = 0
        if variant == "disque-mort":
            machine.refused = ["panic", "crashed", "ext4: FAILED", "witness: FAILED",
                               "not restarted"]
            # Le pilote meurt pendant une lecture d'`ext4d` (celle du dernier
            # secteur, que cette construction fait exprès) ; relancé, il est
            # retrouvé par le relais, qui rejoue la lecture : `ext4d` n'y
            # voit qu'une lecture plus longue, et sert ensuite comme si de
            # rien n'était.
            at = machine.expect(r"^nvme: FAILED killed by the scenario$").end()
            at = machine.expect(r"^init: nvme exited \(\d+\), restarting$", at).end()
            at = machine.expect(r"^ext4: last sector read, the scenario's driver death survived$",
                                at).end()
        elif variant == "disque-panique":
            machine.refused = ["crashed", "ext4: FAILED", "witness: FAILED", "not restarted",
                               "giving up"]
            # Première vie : monté, la fenêtre confiée au relais, puis une
            # panique. `init` doit l'apprendre alors que le relais tient
            # encore la fenêtre (Basalte 0.11.0) et relancer le service.
            at = machine.expect(
                r"^ext4: ext4 volume of 3008 KiB, blocks of 1024, checksums verified$").end()
            at = machine.expect(r"^ext4: dying on purpose, window held by the relay$", at).end()
            at = machine.expect(r"^init: ext4 exited \(\d+\), restarting$", at).end()
        at = machine.expect(
            r"^ext4: ext4 volume of 3008 KiB, blocks of 1024, checksums verified$", at).end()
        at = machine.expect(r"^ext4: serving, read-only$", at).end()
        for line in ROOT:
            at = machine.expect(line, at).end()
        at = machine.expect(r"^witness: read bonjour\.txt, 13 bytes: bonjour ext4$", at).end()
        at = machine.expect(
            r"^witness: read dossier/sous/profond\.txt, 8 bytes: au fond$", at).end()
        at = machine.expect(r"^witness: link lien -> bonjour\.txt, not followed$", at).end()
        at = machine.expect(
            r"^witness: sparse file of 65539 bytes, hole read as zeros$", at).end()
        at = machine.expect(r"^witness: nothing can be written$", at).end()
        # Après les refus, le fichier se lit comme avant.
        at = machine.expect(r"^witness: read bonjour\.txt, 13 bytes: bonjour ext4$", at).end()
        machine.expect(r"^witness: done$", at)
        log = machine.log()
        refused = ["panic", "crashed", "ext4: FAILED", "witness: FAILED"]
        if variant == "disque-mort":
            refused.append("ext4 exited")
            if log.count("nvme: FAILED") != 1:
                raise SystemExit(f"le pilote est mort plus d'une fois\n{log[-3000:]}")
        elif variant == "disque-panique":
            refused += ["FAILED", "nvme exited", "disk exited"]
            if log.count("ext4 exited") != 1 or log.count("dying on purpose") != 1:
                raise SystemExit(f"le service n'est pas mort une fois exactement\n{log[-3000:]}")
        else:
            refused += ["FAILED", "restarting", "ext4 exited"]
        for line in refused:
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print(f"essai-fichiers ({variant}) : disque NVMe servi par Quartz, table GPT lue, "
              "partition ext4 montée, racine listée, fichier, fichier profond, lien et "
              "fichier creux lus, aucune écriture acceptée"
              + (" ; pilote du disque tué pendant une lecture, relancé, rien de perdu"
                 if variant == "disque-mort" else "")
              + (" ; ext4d mort d'une panique, fenêtre tenue par le relais, relancé, servi"
                 if variant == "disque-panique" else ""))
    for line in machine.log().splitlines():
        if line.startswith(("nvme: ", "disk: ", "ext4: ", "witness: ", "init: ")):
            print("  " + line)
    return 0


# La partition d'essai de Silex : son type et son identifiant unique, les
# seuls que le relais d'écriture de Quartz accorde ; sur le disque d'essai,
# ses secteurs, entre deux voisines.
PARTITION_TYPE = "8E0FB31F-03CD-42C8-B7E6-420B8F9DD880"
PARTITION_UNIQUE = "270F876C-8DDC-4754-B653-9728C30EC9F6"
LINUX_TYPE = "0FC63DAF-8483-4772-8E79-3D69D8477DE4"
DISK_SECTORS = 49152
PARTITION_FIRST, PARTITION_SECTORS = 4096, 32768
PARTITIONS = ("partition", "partition-etrangere", "partition-autre-type")
PERSISTENT_LEN = 6000


def partition_image(work: pathlib.Path, variant: str) -> pathlib.Path:
    """Disque d'octets quelconques (une écriture égarée s'y voit, même de
    zéros), la partition d'essai entre deux voisines. `partition-etrangere` :
    un volume ext4 de `mke2fs` dans la partition ; `partition-autre-type` :
    le bon identifiant, le type de Linux."""
    work.mkdir(parents=True, exist_ok=True)
    image = work / "disque.img"
    image.write_bytes(random.Random(0xA4D0).randbytes(DISK_SECTORS * 512))
    kind = LINUX_TYPE if variant == "partition-autre-type" else PARTITION_TYPE
    end = PARTITION_FIRST + PARTITION_SECTORS
    subprocess.run(["sfdisk", "--quiet", str(image)], check=True, text=True,
                   input="label: gpt\n"
                         f"start=2048, size={PARTITION_FIRST - 2048}, type={LINUX_TYPE}\n"
                         f"start={PARTITION_FIRST}, size={PARTITION_SECTORS}, type={kind}, "
                         f"uuid={PARTITION_UNIQUE}, name=silex-essai\n"
                         f"start={end}, size=4096, type={LINUX_TYPE}\n",
                   stdout=subprocess.DEVNULL)
    if variant == "partition-etrangere":
        ext4 = work / "ext4.img"
        ext4.unlink(missing_ok=True)
        subprocess.run(["truncate", "-s", str(PARTITION_SECTORS * 512), str(ext4)], check=True)
        subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-L", "autre", str(ext4)], check=True,
                       env={**os.environ, "E2FSPROGS_FAKE_TIME": "1797163200"})
        data = bytearray(image.read_bytes())
        data[PARTITION_FIRST * 512:end * 512] = ext4.read_bytes()
        image.write_bytes(data)
    return image


def outside(data: bytes) -> bytes:
    """Ce qui est hors de la partition d'essai."""
    return data[:PARTITION_FIRST * 512] + data[(PARTITION_FIRST + PARTITION_SECTORS) * 512:]


def partition_machine(esp: pathlib.Path, work: pathlib.Path, image: pathlib.Path) -> Machine:
    return Machine(esp, work, (
        "-drive", f"file={image},if=none,id=disque,format=raw",
        "-device", "nvme,serial=ardoise,drive=disque",
    ))


def wait_power_off(machine: Machine) -> None:
    """La machine s'éteint d'elle-même (QEMU sort), dans le délai."""
    while time.monotonic() < machine.end:
        if machine.qemu.poll() is not None:
            return
        time.sleep(0.05)
    raise SystemExit(f"la machine ne s'est pas éteinte\n--- journal\n{machine.log()[-3000:]}")


def ardoise_tool() -> pathlib.Path:
    root = pathlib.Path(__file__).resolve().parent.parent
    subprocess.run(["cargo", "build", "--quiet", "--release", "-p", "ardoise"], cwd=root, check=True)
    return root / "target/release/ardoise"


def persistent(i: int) -> int:
    """Octet `i` de `persistant.txt` (le témoin)."""
    return (i * 13 + (i >> 8)) % 251


GRANTED = rf"^partition: {PARTITION_SECTORS} blocks of 512 bytes from block {PARTITION_FIRST}, granted for writing$"
REFUSED_ALWAYS = ["panic", "crashed", "power: the machine did not power off"]


def partition_boot(esp: pathlib.Path, work: pathlib.Path, image: pathlib.Path, boot: int,
                   first: bool) -> tuple[Machine, int]:
    """Un démarrage : la partition accordée, le volume formaté ou monté, les
    fichiers relus. Rend la machine en marche et où lire la suite."""
    machine = partition_machine(esp, work / f"demarrage-{boot}", image)
    machine.refused = ["FAILED", *REFUSED_ALWAYS]
    at = machine.expect(GRANTED).end()
    at = machine.expect(rf"^fs: partition of {PARTITION_SECTORS // 2} KiB granted for writing$", at).end()
    if first:
        at = machine.expect(r"^fs: blank partition formatted, generation 1$", at).end()
    else:
        at = machine.expect(r"^fs: Ardoise volume mounted, generation \d+$", at).end()
    at = machine.expect(r"^fs: serving home$", at).end()
    if first:
        at = machine.expect(r"^witness: no persistent file, first boot$", at).end()
    else:
        at = machine.expect(
            rf"^witness: persistant\.txt read back, {PERSISTENT_LEN} bytes, identical$", at).end()
    return machine, at


def partition(esp: pathlib.Path, work: pathlib.Path, variant: str) -> int:
    image = partition_image(work, variant)
    before = image.read_bytes()
    if variant != "partition":
        machine = partition_machine(esp, work / "demarrage-1", image)
        try:
            machine.refused = list(REFUSED_ALWAYS)
            if variant == "partition-autre-type":
                at = machine.expect(
                    r"^partition: nothing granted, no test partition in the table$").end()
                at = machine.expect(r"^fs: FAILED no partition granted, nothing written$", at).end()
            else:
                at = machine.expect(GRANTED).end()
                at = machine.expect(r"^fs: partition holds ext2, ext3 ou ext4$", at).end()
                at = machine.expect(
                    r"^fs: FAILED foreign partition refused, nothing written$", at).end()
            machine.expect(r"^init: fs exited \(3\), not restarted$", at)
            # Le témoin n'a plus de service ; rien d'autre ne vient.
            time.sleep(1)
            log = machine.log()
            if log.count("fs: FAILED") != 1:
                raise SystemExit(f"le service a été relancé\n{log[-3000:]}")
            for line in ("fs: serving", "formatted", "mounted", *REFUSED_ALWAYS):
                if line in log:
                    raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        finally:
            machine.close()
        if image.read_bytes() != before:
            raise SystemExit("l'image du disque a changé : quelque chose y a écrit")
        print(f"essai-fichiers ({variant}) : "
              + ("partition au bon identifiant mais d'un autre type : rien d'accordé, "
                 "ardoised refuse" if variant == "partition-autre-type"
                 else "partition d'essai qui porte un volume ext4 : refusée")
              + " ; image du disque inchangée à l'octet, partition comprise")
        for line in log.splitlines():
            if line.startswith(("partition: ", "fs: ", "witness: ", "init: fs")):
                print("  " + line)
        return 0

    lines = []
    # 1. Vierge : formatée ; le témoin écrit, valide, éteint la machine.
    machine, at = partition_boot(esp, work, image, 1, True)
    try:
        found = machine.expect(
            rf"^witness: wrote {PERSISTENT_LEN} bytes to persistant\.txt, synced generation (\d+)$",
            at)
        machine.expect(r"^witness: powering off$", found.end())
        wait_power_off(machine)
        lines.append(f"démarrage 1 : vierge, formatée, {PERSISTENT_LEN} octets validés "
                     f"(génération {found[1]}), machine éteinte par l'ACPI")
    finally:
        machine.close()
    if outside(image.read_bytes()) != outside(before):
        raise SystemExit("hors de la partition, le disque a changé (démarrage 1)")
    # 2 et 3. Monté, relu, puis des tours d'écriture que la machine tuée
    # interrompt ; 4 : relu une dernière fois.
    last = 0
    for boot in (2, 3, 4):
        machine, at = partition_boot(esp, work, image, boot, False)
        try:
            if boot == 2:
                at = machine.expect(r"^witness: no burst file yet$", at).end()
            else:
                found = machine.expect(r"^witness: rafale\.bin intact, round (\d+)$", at)
                round_ = int(found[1])
                # Un tour dit est validé : au moins celui-là. Les suivants
                # ont pu être validés sans être dits.
                if round_ < last:
                    raise SystemExit(f"tour {round_} relu, au moins {last} attendu")
                lines.append(f"démarrage {boot} : monté, persistant.txt identique, "
                             f"rafale.bin entier au tour {round_} (dernier tour dit : {last})")
                at = found.end()
            if boot == 4:
                break
            # Quelques tours dits, puis la coupure.
            for _ in range(3):
                at = machine.expect(r"^witness: burst round \d+ synced generation \d+$", at).end()
            # Coupure au milieu des tours qui suivent, à un instant variable.
            time.sleep(random.Random(boot).uniform(0.05, 0.4))
            machine.qemu.kill()
            machine.qemu.wait()
            rounds = [int(m) for m in re.findall(r"^witness: burst round (\d+) synced", machine.log(), re.M)]
            last = max(rounds)
            if boot == 2:
                lines.append(f"démarrage 2 : monté, persistant.txt identique, tours validés "
                             f"(dernier dit : {last}), machine tuée au milieu des écritures")
            else:
                lines.append(f"démarrage {boot} : tours validés (dernier dit : {last}), "
                             "machine tuée de nouveau")
        finally:
            machine.close()
        log = machine.log()
        if "FAILED" in log:
            raise SystemExit(f"« FAILED » dans le journal\n{log[-3000:]}")
        if outside(image.read_bytes()) != outside(before):
            raise SystemExit(f"hors de la partition, le disque a changé (démarrage {boot})")

    # Sur l'hôte : la partition extraite, vérifiée et relue par l'outil.
    volume = work / "partition.img"
    volume.write_bytes(image.read_bytes()[PARTITION_FIRST * 512:(PARTITION_FIRST + PARTITION_SECTORS) * 512])
    tool = ardoise_tool()
    checked = subprocess.run([tool, "check", volume], capture_output=True, text=True)
    if checked.returncode not in (0, 3):
        raise SystemExit(f"ardoise check : {checked.returncode}\n{checked.stdout}{checked.stderr}")
    content = subprocess.run([tool, "cat", volume, "home/persistant.txt"], capture_output=True,
                             check=True).stdout
    if content != bytes(persistent(i) for i in range(PERSISTENT_LEN)):
        raise SystemExit("persistant.txt relu sur l'hôte : différent")
    lines.append("sur l'hôte : ardoise check "
                 + ("sain" if checked.returncode == 0 else "sain, superblocs dégradés")
                 + f", persistant.txt identique ; hors de la partition, {len(outside(before))} "
                 "octets inchangés après chaque démarrage")
    print(f"essai-fichiers ({variant}) : " + " ; ".join(lines))
    for line in checked.stdout.splitlines():
        print("  " + line)
    return 0


# Ce que disent, dans l'ordre, le témoin des poignées dérivées et son
# enfant (qui écrit par le journal du témoin, sous le même nom).
SUBTREE = (
    r"^witness: handle bounded to Documents derived \(send, duplicate, transfer\)$",
    r"^witness: round trip, init handle \d+ ns, derived handle \d+ ns$",
    r"^witness: its own handle from init cannot be given$",
    r"^witness: lists /Documents, nothing from beside it, reads lettre\.txt$",
    r"^witness: wrote de-l-enfant\.txt inside /Documents$",
    r"^witness: nothing outside /Documents: \.\., absolute paths, rename upward refused$",
    r"^witness: read-only handle derived from its own; writes and a writable derivation "
    r"refused$",
    r"^witness: child saw only /Documents and exited 0$",
    r"^witness: outside Documents unchanged, the child's file inside$",
    r"^witness: derived handle released, it no longer answers$",
    r"^witness: powering off$",
)


def subtree(esp: pathlib.Path, work: pathlib.Path) -> int:
    """Un enfant qui ne voit que /Documents, par une poignée dérivée."""
    machine = Machine(esp, work)
    try:
        machine.expect(r"^fs: serving home$")
        at = 0
        for line in SUBTREE:
            at = machine.expect(line, at).end()
        wait_power_off(machine)
        log = machine.log()
        for line in ("FAILED", "panic", "crashed", "restarting"):
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print("essai-fichiers (sous-arbre) : poignée dérivée bornée à Documents, enfant "
              "lancé avec elle seule, rien vu ni touché au-dehors, lecture seule tenue, "
              "poignée rendue puis morte, machine éteinte")
        for line in log.splitlines():
            if line.startswith(("fs: ", "witness: ", "init: ")):
                print("  " + line)
        return 0
    finally:
        machine.close()


PRIVATE = (
    r"^fs: client 1 bureau shares home, private folder by handle$",
    r"^fs: client 2 reseau in its private folder only$",
    # Les comptes (0.18.0) : home et le dossier privé du bureau ensemble,
    # celui de reseau à part, sa place gardée.
    r"^fs: quota of home: \d+ KiB of 1048576 KiB, \d+ of 100000 files$",
    r"^fs: quota of reseau: \d+ KiB of 256 KiB, 1 of 8 files, room kept$",
    r"^fs: serving 2 clients of the table, private folders under prive/$",
)

# Le bureau remplit le volume quand reseau le demande ; reseau écrit encore
# dans son dossier privé, et se voit refuser ce qui passe son quota.
QUOTA_WITNESS = (
    r"^bureau: bureau filled the volume, \d+ KiB in home, refused for lack of space$",
    r"^reseau: reseau keeps writing in its private folder, the volume full$",
    r"^reseau: reseau refused beyond its quota, 320 KiB and file 9$",
)

PRIVATE_WITNESS = (
    r"^bureau: bureau reached nothing of reseau's folder, "
    r"by path or derived handle$",
    r"^bureau: bureau has its own private folder, apart from home$",
    r"^bureau: powering off$",
)


def private(esp: pathlib.Path, work: pathlib.Path) -> int:
    """Dossiers privés : `reseau` garde sa phrase, le bureau et un intrus
    n'y atteignent pas."""
    machine = Machine(esp, work)
    try:
        at = 0
        for line in PRIVATE:
            at = machine.expect(line, at).end()
        # Remplir 8 Mio par demandes de 256 octets : plus long sans KVM.
        machine.end += 180
        quota = at
        for line in QUOTA_WITNESS:
            quota = machine.expect(line, quota).end()
        # `reseau` et l'intrus, dans un ordre quelconque, avant le bureau.
        first = machine.expect(
            r"^reseau: reseau keeps its phrase in its private folder, "
            r"home out of reach$", at).end()
        second = machine.expect(
            r"^intrus: a caller absent from the table is denied$", at).end()
        at = max(first, second)
        for line in PRIVATE_WITNESS:
            at = machine.expect(line, at).end()
        wait_power_off(machine)
        log = machine.log()
        for line in ("FAILED", "panic", "crashed", "restarting", "serving home"):
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print("essai-fichiers (prive) : table des clients lue, comptes rangés ; le "
              "bureau remplit le volume, reseau écrit encore dans son dossier privé et "
              "se voit refuser ce qui passe son quota d'octets et de fichiers ; "
              "phrase de reseau dans son "
              "dossier privé, home hors de sa portée ; le bureau ne l'atteint ni par .., "
              "ni par chemin absolu, ni par son nom, ni par poignée dérivée ; intrus "
              "refusé ; dossier privé du bureau à part ; machine éteinte")
        for line in log.splitlines():
            if line.startswith(("fs: ", "bureau: ", "reseau: ", "intrus: ", "init: ")):
                print("  " + line)
        return 0
    finally:
        machine.close()


# Le scénario `chiffre` : phrases d'essai (publiques) et contenu des
# fichiers du témoin (`services/keys-witness`).
CHIFFRE_PHRASE = b"phrase d'essai du scenario chiffre"
CHIFFRE_NEW_PHRASE = b"nouvelle phrase d'essai du scenario"
CHIFFRE_FILES = ((".reseau", 1, 600), ("grand.bin", 2, 20_000))


def witness_byte(seed: int, i: int) -> int:
    return (i * 197 + seed * 41 + (i >> 7)) % 251


def encrypted(esp: pathlib.Path, work: pathlib.Path) -> int:
    image = partition_image(work, "partition")
    before = image.read_bytes()
    lines = []
    machine = partition_machine(esp, work / "demarrage-1", image)
    try:
        machine.refused = ["FAILED", *REFUSED_ALWAYS]
        at = machine.expect(GRANTED).end()
        at = machine.expect(r"^fs: blank partition formatted, generation 1$", at).end()
        at = machine.expect(r"^fs: hardware random ready, private folders can be encrypted$", at).end()
        at = machine.expect(r"^fs: serving 1 clients of the table, private folders under prive/$", at).end()
        at = machine.expect(r"^witness: clear volume, activating encryption$", at).end()
        start = time.monotonic()
        at = machine.expect(r"^fs: volume reformatted encrypted, clients admitted again$", at).end()
        at = machine.expect(r"^fs: serving 1 clients of the table, private folders under prive/$", at).end()
        at = machine.expect(
            r"^witness: activated, recovery key of 32 bytes received, not logged$", at).end()
        activation = time.monotonic() - start
        found = machine.expect(
            r"^witness: private files written encrypted, synced generation (\d+)$", at)
        machine.expect(r"^witness: powering off$", found.end())
        wait_power_off(machine)
        lines.append(f"démarrage 1 : vierge, formatée, chiffrement activé (partition reformatée, "
                     f"admission refaite, {activation:.1f} s), deux fichiers privés validés "
                     f"(génération {found[1]}), machine éteinte")
    finally:
        machine.close()
    if outside(image.read_bytes()) != outside(before):
        raise SystemExit("hors de la partition, le disque a changé (démarrage 1)")
    machine = partition_machine(esp, work / "demarrage-2", image)
    try:
        machine.refused = ["FAILED", *REFUSED_ALWAYS]
        at = machine.expect(GRANTED).end()
        at = machine.expect(r"^fs: Ardoise volume mounted, generation \d+$", at).end()
        for pattern in (r"^witness: locked, encrypted content refused$",
                        r"^witness: wrong phrase and wrong recovery key refused$",
                        r"^witness: unlocked by the phrase, both files identical$",
                        r"^witness: phrase changed, old one refused, new one opens$",
                        r"^witness: powering off$"):
            at = machine.expect(pattern, at).end()
        wait_power_off(machine)
        lines.append("démarrage 2 : verrouillé, lecture et mauvais secrets refusés, la phrase "
                     "ouvre, fichiers identiques, phrase changée (l'ancienne refusée)")
    finally:
        machine.close()
    data = image.read_bytes()
    if outside(data) != outside(before):
        raise SystemExit("hors de la partition, le disque a changé (démarrage 2)")
    log = machine.log() + "\n" + (work / "demarrage-1" / "serie.log").read_text(errors="replace")
    for secret in (CHIFFRE_PHRASE, CHIFFRE_NEW_PHRASE):
        if secret in data or secret.decode() in log:
            raise SystemExit(f"phrase {secret!r} dans l'image ou au journal")
    volume = work / "partition.img"
    volume.write_bytes(data[PARTITION_FIRST * 512:(PARTITION_FIRST + PARTITION_SECTORS) * 512])
    if b"Bienvenue dans Silex" in volume.read_bytes():
        raise SystemExit("l'accueil du volume d'avant le chiffrement survit sur la partition")
    # Noms chiffrés (0.21.0) : le dossier privé ne montre aucun nom.
    for name, _, _ in CHIFFRE_FILES:
        if name.encode() in volume.read_bytes():
            raise SystemExit(f"le nom {name} en clair sur la partition")
    tool = ardoise_tool()
    checked = subprocess.run([tool, "check", volume], capture_output=True, text=True)
    if checked.returncode not in (0, 3):
        raise SystemExit(f"ardoise check : {checked.returncode}\n{checked.stdout}{checked.stderr}")
    for name, seed, size in CHIFFRE_FILES:
        want = bytes(witness_byte(seed, i) for i in range(size))
        if want[:64] in data:
            raise SystemExit(f"{name} en clair dans l'image")
        path = f"prive/bureau/{name}"
        locked = subprocess.run([tool, "cat", volume, path], capture_output=True, input=b"")
        if locked.returncode != 2 or "verrouillé" not in locked.stderr.decode():
            raise SystemExit(f"{name} lu sans phrase : {locked}")
        got = subprocess.run([tool, "cat", volume, path, "--phrase"], capture_output=True,
                             input=CHIFFRE_NEW_PHRASE + b"\n")
        if got.returncode != 0 or got.stdout != want:
            raise SystemExit(f"{name} relu sur l'hôte : différent ({got.returncode}, "
                             f"{got.stderr.decode()})")
    lines.append("sur l'hôte : ardoise check "
                 + ("sain" if checked.returncode == 0 else "sain, superblocs dégradés")
                 + ", ni fichiers ni noms ni phrases ni accueil d'avant dans l'image, fichiers refusés "
                 "sans phrase et relus avec la nouvelle ; hors de la partition, "
                 f"{len(outside(before))} octets inchangés")
    print("essai-fichiers (chiffre) : " + " ; ".join(lines))
    for line in log.splitlines():
        if line.startswith(("fs: ", "witness: ")):
            print("  " + line)
    return 0


def main() -> int:
    work = pathlib.Path(sys.argv[2])
    variant = sys.argv[3] if len(sys.argv) > 3 else "fichiers"
    if variant not in ("fichiers", "mort", "sous-arbre", "prive", "chiffre", *DISKS, *PARTITIONS):
        raise SystemExit(f"variante inconnue : {variant}")
    if variant == "sous-arbre":
        return subtree(pathlib.Path(sys.argv[1]), work)
    if variant == "prive":
        return private(pathlib.Path(sys.argv[1]), work)
    if variant == "chiffre":
        return encrypted(pathlib.Path(sys.argv[1]), work)
    if variant in PARTITIONS:
        return partition(pathlib.Path(sys.argv[1]), work, variant)
    if variant in DISKS:
        machine, image, before = disk_machine(pathlib.Path(sys.argv[1]), work, variant)
        try:
            code = disk(machine, variant)
        finally:
            machine.close()
        # Lecture seule, constatée sur le disque lui-même.
        if image.read_bytes() != before:
            raise SystemExit("l'image du disque a changé : quelque chose y a écrit")
        print(f"essai-fichiers ({variant}) : image du disque inchangée, à l'octet")
        return code
    machine = Machine(pathlib.Path(sys.argv[1]), work)
    try:
        machine.expect(r"^fs: memory volume of 8192 KiB formatted, nothing survives a restart$")
        machine.expect(r"^fs: serving home$")
        at = 0
        for line in HOME:
            at = machine.expect(line, at).end()
        at = machine.expect(r"^witness: read \d+ bytes: Bienvenue dans Silex\.$", at).end()
        at = machine.expect(r"^witness: created, wrote and read back 1000 bytes$", at).end()
        at = machine.expect(
            r"^witness: renamed essai/neuf\.bin to Documents/vieux\.bin$", at).end()
        found = machine.expect(r"^witness: removed, synced generation (\d+)$", at)
        # Le volume construit est en génération 1 ; deux validations ont
        # trouvé quelque chose à écrire.
        if int(found[1]) != 3:
            raise SystemExit(f"génération {found[1]} après deux validations, 3 attendue")
        at = machine.expect(r"^witness: confined to its subtree$", found.end()).end()
        # 0.20.0 : gros fichier sous un nom d'à côté, copie côté service
        # (2 Mio en trois appels : deux pleins, le dernier rend 0), espace
        # suivi, dates connues ou dites inconnues.
        at = machine.expect(
            r"^witness: staged 2097152 bytes, installed, copied by the service in 3 calls, "
            r"space followed, dates (known \(UTC\)|unknown \(no UTC time\))$", at).end()
        if variant == "mort":
            machine.refused = ["witness: FAILED", "panic", "not restarted"]
            at = machine.expect(r"^fs: FAILED killed by the scenario$", at).end()
            at = machine.expect(r"^init: fs exited \(7\), restarting$", at).end()
            at = machine.expect(r"^fs: serving home$", at).end()
            at = machine.expect(
                r"^witness: service restarted, old handle refused, volume fresh, "
                r"\d+ failed calls$", at).end()
        else:
            at = machine.expect(r"^witness: service stayed alive$", at).end()
        # Après tout cela, le sous-arbre est celui du départ.
        for line in HOME:
            at = machine.expect(line, at).end()
        machine.expect(r"^witness: done$", at)

        log = machine.log()
        refused = ["witness: FAILED", "panic", "crashed"]
        if variant != "mort":
            refused += ["FAILED", "restarting"]
        for line in refused:
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print(f"essai-fichiers ({variant}) : sous-arbre listé, fichier d'accueil lu, "
              "1 000 octets créés, relus, renommés, supprimés, validés, témoin confiné, "
              "2 Mio écrits à côté, installés, copiés côté service, espace et dates lus"
              + (" ; service tué, relancé par init, poignée d'avant refusée, volume neuf"
                 if variant == "mort" else ""))
        for line in log.splitlines():
            if line.startswith(("fs: ", "witness: ", "init: ")):
                print("  " + line)
        return 0
    finally:
        machine.close()


if __name__ == "__main__":
    sys.exit(main())
