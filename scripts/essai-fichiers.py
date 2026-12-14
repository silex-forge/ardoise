#!/usr/bin/env python3
"""Scénario QEMU du service de fichiers : sur Basalte, `ardoised` sert un
client isolé, le témoin, qui tient la place de l'explorateur.

Usage : essai-fichiers.py <partition de démarrage> <dossier de travail> [fichiers|mort]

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

Ce que cela ne prouve pas : un disque (aucun pilote de blocs n'existe
encore, rien ne survit à l'arrêt ni à la mort du service), deux clients à
la fois, ni le matériel réel.

Commande lourde (QEMU) : sur une machine partagée, à lancer sous un plafond
de mémoire.
"""
import os
import pathlib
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
    def __init__(self, esp: pathlib.Path, work: pathlib.Path):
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
    r"^fs-witness: entry Bienvenue\.txt file \d+$",
    r"^fs-witness: entry Documents directory 1$",
    r"^fs-witness: entry Images directory 0$",
    r"^fs-witness: listed 3 entries$",
]


def main() -> int:
    work = pathlib.Path(sys.argv[2])
    variant = sys.argv[3] if len(sys.argv) > 3 else "fichiers"
    if variant not in ("fichiers", "mort"):
        raise SystemExit(f"variante inconnue : {variant}")
    machine = Machine(pathlib.Path(sys.argv[1]), work)
    try:
        machine.expect(r"^ardoised: memory volume of 8192 KiB formatted, nothing survives a restart$")
        machine.expect(r"^ardoised: serving home$")
        at = 0
        for line in HOME:
            at = machine.expect(line, at).end()
        at = machine.expect(r"^fs-witness: read \d+ bytes: Bienvenue dans Silex\.$", at).end()
        at = machine.expect(r"^fs-witness: created, wrote and read back 1000 bytes$", at).end()
        at = machine.expect(
            r"^fs-witness: renamed essai/neuf\.bin to Documents/vieux\.bin$", at).end()
        found = machine.expect(r"^fs-witness: removed, synced generation (\d+)$", at)
        # Le volume construit est en génération 1 ; deux validations ont
        # trouvé quelque chose à écrire.
        if int(found[1]) != 3:
            raise SystemExit(f"génération {found[1]} après deux validations, 3 attendue")
        at = machine.expect(r"^fs-witness: confined to its subtree$", found.end()).end()
        if variant == "mort":
            machine.refused = ["fs-witness: FAILED", "panic", "not restarted"]
            at = machine.expect(r"^ardoised: FAILED killed by the scenario$", at).end()
            at = machine.expect(r"^init: fs exited \(7\), restarting$", at).end()
            at = machine.expect(r"^ardoised: serving home$", at).end()
            at = machine.expect(
                r"^fs-witness: service restarted, old handle refused, volume fresh, "
                r"\d+ failed calls$", at).end()
        else:
            at = machine.expect(r"^fs-witness: service stayed alive$", at).end()
        # Après tout cela, le sous-arbre est celui du départ.
        for line in HOME:
            at = machine.expect(line, at).end()
        machine.expect(r"^fs-witness: done$", at)

        log = machine.log()
        refused = ["fs-witness: FAILED", "panic", "crashed"]
        if variant != "mort":
            refused += ["FAILED", "restarting"]
        for line in refused:
            if line in log:
                raise SystemExit(f"« {line} » dans le journal\n{log[-3000:]}")
        print(f"essai-fichiers ({variant}) : sous-arbre listé, fichier d'accueil lu, "
              "1 000 octets créés, relus, renommés, supprimés, validés, témoin confiné"
              + (" ; service tué, relancé par init, poignée d'avant refusée, volume neuf"
                 if variant == "mort" else ""))
        for line in log.splitlines():
            if line.startswith(("ardoised: ", "fs-witness: ", "init: ")):
                print("  " + line)
        return 0
    finally:
        machine.close()


if __name__ == "__main__":
    sys.exit(main())
