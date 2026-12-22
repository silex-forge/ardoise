//! Plancher des libérations (conception, 5.11) : la part de l'espace libre
//! fermée à tout ce qui ne libère rien, domaine système compris, pour
//! qu'une suppression ou une troncature à zéro, validée seule, passe
//! toujours.
//!
//! Une libération écrit par copie sur écriture comme le reste : elle a
//! besoin de blocs libres avant d'en rendre. Le plancher borne par excès ce
//! qu'alloue la validation d'**une** suppression (une troncature à zéro
//! coûte moins) : le dossier, le chemin de trois objets dans leur table, la
//! carte d'espace entière, la table des domaines. Il y ajoute les blocs de
//! la carte qui n'existent pas encore : une validation peut les faire
//! naître sans que rien ne les ait comptés.

use ardoise_format::{
    BITMAP_BITS, BLOCK_SIZE, DOMAIN_SIZE, MAX_INLINE, radix_capacity, radix_height_for,
};

use crate::tree::extent_tree_nodes;

/// Ce dont dépendent le plancher et la croissance des métadonnées.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    /// Blocs du volume.
    pub(crate) total: u64,
    /// Réserve du superbloc.
    pub(crate) reserved: u64,
    /// Niveau de la racine de la carte d'espace.
    pub(crate) map_level: u8,
    /// Prochain identifiant d'objet.
    pub(crate) objects: u64,
    /// Nombre de domaines.
    pub(crate) domains: u64,
}

/// Nœuds d'un radix dense qui couvre `n` indices.
fn radix_nodes(n: u64) -> u64 {
    let n = n.max(1);
    (1..=radix_height_for(n)).fold(0u64, |sum, h| {
        sum.saturating_add(n.div_ceil(radix_capacity(h)))
    })
}

/// Blocs de la carte d'espace d'un volume dont toutes les feuilles existent.
fn map_blocks(total: u64) -> u64 {
    let leaves = total.div_ceil(BITMAP_BITS);
    leaves.saturating_add(radix_nodes(leaves))
}

/// Blocs de la table des domaines, écrite en étendues d'un bloc : en tout,
/// et réécrits quand l'usage de deux domaines change (celui de l'objet, et
/// le domaine système où la table se compte).
fn domain_blocks(domains: u64) -> (u64, u64) {
    let bytes = domains.saturating_mul(DOMAIN_SIZE as u64);
    if bytes <= MAX_INLINE as u64 {
        return (1, 1);
    }
    let data = bytes.div_ceil(BLOCK_SIZE as u64);
    let tree = extent_tree_nodes(usize::try_from(data).unwrap_or(usize::MAX), false);
    (
        data.saturating_add(tree).saturating_add(1),
        data.min(2).saturating_add(tree).saturating_add(1),
    )
}

/// Nœuds internes qu'un dossier peut avoir sans que ses suppressions
/// sortent du plancher : au-delà, il ne grandit plus.
pub(crate) fn dir_allowance(reserved: u64) -> u64 {
    (reserved / 8).max(1)
}

/// Nœuds de la table des objets sur le chemin des identifiants
/// `[from, to)` : ceux qu'une validation qui les attribue peut ajouter
/// (niveaux neufs au-dessus de la racine, nœuds vidés qui renaissent).
fn table_span(from: u64, to: u64) -> u64 {
    let Some(last) = to.checked_sub(1).filter(|last| *last >= from) else {
        return 0;
    };
    (1..=radix_height_for(to)).fold(0u64, |sum, h| {
        let node = |id: u64| id.checked_div(radix_capacity(h)).unwrap_or(0);
        sum.saturating_add(node(last))
            .saturating_sub(node(from))
            .saturating_add(1)
    })
}

/// Le plancher : blocs libres qu'aucune opération qui ne libère rien ne
/// peut entamer.
pub(crate) fn floor(s: &Shape) -> u64 {
    // Nœud et feuille du dossier, ses nœuds internes.
    let dir = dir_allowance(s.reserved).saturating_add(2);
    // Chemins de l'objet, de son dossier et de la table des domaines,
    // racine commune.
    let level = u64::from(radix_height_for(s.objects.max(1)).saturating_sub(1));
    let table = level.saturating_mul(3).saturating_add(1);
    // Toute la carte réécrite, et ceux de ses blocs qui n'existent pas
    // encore : seul un chemin existe à coup sûr.
    let map = map_blocks(s.total);
    let absent = map.saturating_sub(u64::from(s.map_level).saturating_add(2));
    dir.saturating_add(table)
        .saturating_add(map)
        .saturating_add(absent)
        .saturating_add(domain_blocks(s.domains).1)
}

/// Blocs de métadonnées que la validation en attente peut ajouter pour de
/// bon, hors des objets, en passant de `from` à `to` : nœuds de la table
/// des objets et blocs de la table des domaines.
pub(crate) fn growth(from: &Shape, to: &Shape) -> u64 {
    let domains = domain_blocks(to.domains)
        .0
        .saturating_sub(domain_blocks(from.domains).0);
    table_span(from.objects, to.objects).saturating_add(domains)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(total: u64, reserved: u64, objects: u64, domains: u64) -> Shape {
        Shape {
            total,
            reserved,
            map_level: 0,
            objects,
            domains,
        }
    }

    #[test]
    fn the_floor_of_a_small_volume_is_one_removal() {
        // Dossier (2 + 1 nœud interne), table (1), carte (feuille et
        // racine), table des domaines dans son nœud (1).
        assert_eq!(floor(&shape(64, 8, 16, 1)), 3 + 1 + 2 + 1);
        // 25 domaines : la table sort de son nœud (un bloc de données).
        assert_eq!(floor(&shape(64, 8, 16, 24)), 7);
        assert_eq!(floor(&shape(64, 8, 16, 25)), 8);
        // 33 domaines : deux blocs de données, deux réécrits au plus.
        assert_eq!(floor(&shape(64, 8, 16, 33)), 9);
        assert_eq!(floor(&shape(64, 8, 16, 32 * 40)), 9);
        // 97 blocs de données : une étendue par bloc, donc un arbre.
        assert_eq!(floor(&shape(64, 8, 16, 32 * 96 + 1)), 3 + 1 + 2 + 4);
        // Table des objets à deux, puis trois niveaux : trois chemins.
        assert_eq!(floor(&shape(64, 8, 127, 1)), 7);
        assert_eq!(floor(&shape(64, 8, 128, 1)), 10);
        assert_eq!(floor(&shape(64, 8, 127 * 127 + 1, 1)), 13);
        // Dossiers : un huitième de la réserve en nœuds internes.
        assert_eq!(
            floor(&shape(1 << 20, 4096, 16, 1)),
            2 + 512 + 1 + 34 + 32 + 1
        );
    }

    #[test]
    fn the_map_term_counts_every_block_and_the_missing_ones_twice() {
        // Trois feuilles et leur racine ; un seul chemin existe à coup sûr.
        let s = shape(2 * BITMAP_BITS + 600, 4096, 16, 1);
        assert_eq!(map_blocks(s.total), 4);
        assert_eq!(floor(&s), 2 + 512 + 1 + 4 + 2 + 1);
        // Racine de niveau 1 : un bloc de plus existe à coup sûr.
        let deep = Shape { map_level: 1, ..s };
        assert_eq!(floor(&deep), floor(&s) - 1);
        // 128 feuilles : deux niveaux de radix (128 + 2 + 1).
        assert_eq!(map_blocks(128 * BITMAP_BITS), 131);
        assert_eq!(map_blocks(1), 2);
    }

    #[test]
    fn growth_counts_the_table_nodes_of_new_identifiers_and_domain_blocks() {
        let at = |objects, domains| shape(64, 8, objects, domains);
        assert_eq!(growth(&at(16, 1), &at(16, 1)), 0);
        // Un objet de plus dans le même nœud : un nœud vidé peut renaître.
        assert_eq!(growth(&at(16, 1), &at(17, 1)), 1);
        assert_eq!(growth(&at(16, 1), &at(127, 1)), 1);
        // Le 128e identifiant : une feuille et une racine de plus.
        assert_eq!(growth(&at(127, 1), &at(128, 1)), 2);
        // Deux feuilles touchées, sous la même racine.
        assert_eq!(growth(&at(126, 1), &at(128, 1)), 3);
        assert_eq!(growth(&at(128, 1), &at(255, 1)), 3);
        // Troisième niveau : feuille, nœud du milieu, racine.
        assert_eq!(growth(&at(127 * 127, 1), &at(127 * 127 + 1, 1)), 3);
        // Identifiants en arrière : rien.
        assert_eq!(growth(&at(17, 1), &at(16, 1)), 0);
        // Le 25e domaine : un bloc de données.
        assert_eq!(growth(&at(16, 24), &at(16, 25)), 1);
        assert_eq!(growth(&at(16, 25), &at(16, 32)), 0);
        assert_eq!(growth(&at(16, 32), &at(16, 33)), 1);
        // Le 97e bloc de données amène l'arbre d'étendues.
        assert_eq!(growth(&at(16, 32 * 96), &at(16, 32 * 96 + 1)), 2);
    }
}
