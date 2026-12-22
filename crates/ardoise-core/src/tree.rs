//! Formes canoniques des arbres B+ (5.10), communes à la construction
//! d'image et à l'écriture en ligne : un contenu donné n'a qu'une forme,
//! si bien que le nombre de blocs d'un objet se calcule avant de l'écrire.

use alloc::vec::Vec;

use ardoise_format::{
    Block, BlockKind, EXTENT_INNER_MAX, EXTENT_LEAF_MAX, EXTENT_LEAF_MAX_SEALED, Extent,
    ExtentNode, FormatError, NODE_SPACE, Pointer, dir_inner_entry_size, max_node_extents,
};

/// Étendues d'une feuille d'arbre d'étendues, scellées ou non.
const fn leaf_max(sealed: bool) -> usize {
    if sealed {
        EXTENT_LEAF_MAX_SEALED
    } else {
        EXTENT_LEAF_MAX
    }
}

/// `items` en `ceil(n / max)` groupes successifs de tailles égales à un
/// près : chacun en a au moins deux dès que `n > max ≥ 2`.
pub(crate) fn balanced<T>(items: &[T], max: usize) -> impl Iterator<Item = &[T]> {
    let groups = items.len().div_ceil(max.max(1)).max(1);
    // `groups` ≥ 1 : division et reste ne peuvent pas échouer.
    let per = items.len().checked_div(groups).unwrap_or(0);
    let extra = items.len().checked_rem(groups).unwrap_or(0);
    let mut rest = items;
    (0..groups).map(move |g| {
        let n = per.saturating_add(usize::from(g < extra)).min(rest.len());
        let (head, tail) = rest.split_at(n);
        rest = tail;
        head
    })
}

/// Un dernier groupe d'un seul élément reçoit le dernier élément du groupe
/// précédent : un nœud interne a au moins deux enfants (5.10). Les deux
/// tiennent dans un nœud (deux entrées internes font au plus 578 octets) et
/// le groupe précédent, qui a débordé, en garde au moins treize.
pub(crate) fn at_least_two<T>(mut groups: Vec<Vec<T>>) -> Vec<Vec<T>> {
    let n = groups.len();
    if n >= 2 && groups.last().is_some_and(|g| g.len() == 1) {
        let moved = groups.get_mut(n.saturating_sub(2)).and_then(Vec::pop);
        if let (Some(m), Some(last)) = (moved, groups.last_mut()) {
            last.insert(0, m);
        }
    }
    groups
}

/// Groupes successifs dont la taille cumulée tient dans un nœud.
pub(crate) fn pack<T>(items: Vec<T>, size: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut used = 0usize;
    for it in items {
        let s = size(&it);
        if !cur.is_empty() && used.saturating_add(s) > NODE_SPACE {
            out.push(core::mem::take(&mut cur));
            used = 0;
        }
        used = used.saturating_add(s);
        cur.push(it);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Arbre d'étendues de plus de 96 étendues (42 scellées), de bas en haut :
/// feuilles de 127 au plus (56 scellées), internes de 101 au plus, groupes
/// égalisés. `emit` écrit un nœud et rend son pointeur ; la racine est
/// rendue.
pub(crate) fn extent_tree<E: From<FormatError>>(
    extents: &[Extent],
    id: u64,
    generation: u64,
    mut emit: impl FnMut(&Block, BlockKind, u8) -> Result<Pointer, E>,
) -> Result<Pointer, E> {
    let mut level = 0u8;
    let mut nodes: Vec<(u32, Pointer)> = Vec::new();
    let sealed = extents.first().is_some_and(|e| e.seal.is_some());
    for chunk in balanced(extents, leaf_max(sealed)) {
        let key = chunk.first().map_or(0, |e| e.logical);
        let b = ExtentNode::Leaf(chunk.to_vec()).encode(id, generation, 0)?;
        nodes.push((key, emit(&b, BlockKind::ExtentTree, 0)?));
    }
    while nodes.len() > 1 {
        level = level.saturating_add(1);
        let mut up = Vec::new();
        // Groupes égalisés : un nœud interne a au moins deux enfants (5.10).
        for chunk in balanced(&nodes, EXTENT_INNER_MAX) {
            let key = chunk.first().map_or(0, |(k, _)| *k);
            let b = ExtentNode::Inner(chunk.to_vec()).encode(id, generation, level)?;
            up.push((key, emit(&b, BlockKind::ExtentTree, level)?));
        }
        nodes = up;
    }
    nodes
        .first()
        .map(|(_, p)| *p)
        .ok_or_else(|| FormatError::BadEntryCount.into())
}

/// Nombre de nœuds de l'arbre que [`extent_tree`] écrit pour `n` étendues
/// (0 tant qu'elles tiennent dans le nœud d'objet), scellées ou non.
pub(crate) fn extent_tree_nodes(n: usize, sealed: bool) -> u64 {
    if n <= max_node_extents(sealed) {
        return 0;
    }
    let mut count = n.div_ceil(leaf_max(sealed));
    let mut total = count;
    while count > 1 {
        count = count.div_ceil(EXTENT_INNER_MAX);
        total = total.saturating_add(count);
    }
    total as u64
}

/// Niveaux internes d'un arbre de dossier au-dessus de ses feuilles
/// `(clé, désignation)`, de bas en haut ; nœuds remplis tant que la place
/// le permet. `emit(niveau, entrées)` écrit un nœud interne. Rend la
/// racine (la feuille elle-même s'il n'y en a qu'une, rien sans feuille).
pub(crate) fn dir_levels<K: Clone, P, E>(
    mut nodes: Vec<(K, P)>,
    len: impl Fn(&K) -> usize,
    mut emit: impl FnMut(u8, Vec<(K, P)>) -> Result<P, E>,
) -> Result<Option<P>, E> {
    let mut level = 0u8;
    while nodes.len() > 1 {
        level = level.saturating_add(1);
        let mut up = Vec::new();
        for group in at_least_two(pack(nodes, |(k, _)| dir_inner_entry_size(len(k)))) {
            if let Some(key) = group.first().map(|(k, _)| k.clone()) {
                up.push((key, emit(level, group)?));
            }
        }
        nodes = up;
    }
    Ok(nodes.into_iter().next().map(|(_, p)| p))
}

/// Nombre de nœuds internes que [`dir_levels`] écrit au-dessus de feuilles
/// dont les clés ont ces longueurs.
pub(crate) fn dir_inner_nodes(key_lens: Vec<usize>) -> u64 {
    let mut count = 0u64;
    let nodes = key_lens.into_iter().map(|l| (l, ())).collect();
    let _: Result<_, core::convert::Infallible> = dir_levels(
        nodes,
        |l| *l,
        |_, _| {
            count = count.saturating_add(1);
            Ok(())
        },
    );
    count
}
