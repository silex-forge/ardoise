//! L'effacement des secrets, seul code `unsafe` du crate.
//!
//! Onyx efface ses propres tampons par `zeroize`, mais n'en exporte pas de
//! fonction ; `ardoise-proto`, dépendance de `std` (`rustc-dep-of-std`),
//! ne peut pas prendre `zeroize`. Une seule fonction donc, la même pour le
//! client et pour le service (`ardoise-serve` l'emploie) : écritures
//! volatiles, que le compilateur ne peut ni retirer ni fusionner, puis une
//! barrière qui l'empêche de déplacer après elle une lecture ou une
//! écriture du tampon.

use core::sync::atomic::{Ordering, compiler_fence};

/// Met `buf` à zéro sans que le compilateur puisse retirer l'écriture, même
/// si `buf` n'est plus lu ensuite.
pub fn wipe(buf: &mut [u8]) {
    let len = buf.len();
    // SAFETY : `buf` est une zone exclusive, vivante et inscriptible de
    // `len` octets.
    #[allow(unsafe_code)]
    unsafe {
        wipe_raw(buf.as_mut_ptr(), len);
    }
}

/// Met à zéro les `len` octets à partir de `ptr`, par écritures volatiles,
/// sans jamais créer de référence ni lire : la zone peut tenir des octets
/// non initialisés (capacité jamais remplie, bourrage d'une structure).
///
/// # Safety
/// `ptr` désigne une zone vivante de `len` octets, inscriptible, qu'aucune
/// autre référence ne vise pendant l'appel.
#[allow(unsafe_code)]
pub unsafe fn wipe_raw(ptr: *mut u8, len: usize) {
    // Octet par octet jusqu'à un mot aligné, puis mot par mot (huit fois
    // moins d'écritures : chaque bloc rendu par `ardoised` passe ici), puis
    // la fin octet par octet.
    let word = core::mem::size_of::<usize>();
    let head = ptr.align_offset(core::mem::align_of::<usize>()).min(len);
    let words = len.saturating_sub(head).checked_div(word).unwrap_or(0);
    for i in 0..head {
        // SAFETY : `i < head <= len`, dans la zone garantie.
        unsafe { core::ptr::write_volatile(ptr.add(i), 0) };
    }
    // SAFETY : `ptr + head` est aligné pour `usize` (`align_offset`) et
    // `head + words * word <= len`.
    let aligned = unsafe { ptr.add(head) }.cast::<usize>();
    for i in 0..words {
        // SAFETY : mot `i < words`, aligné, dans la zone garantie.
        unsafe { core::ptr::write_volatile(aligned.add(i), 0) };
    }
    let tail = head.saturating_add(words.saturating_mul(word));
    for i in tail..len {
        // SAFETY : `i < len`, dans la zone garantie.
        unsafe { core::ptr::write_volatile(ptr.add(i), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Allocateur qui efface chaque bloc avant de le rendre à `A` : aucun
/// clair (contenu déchiffré, nom, phrase, clé copiée) ne reste dans la
/// mémoire libérée, au verrouillage ni après (relecture de Silex 0.46.0).
/// Un agrandissement passe par la méthode par défaut de `GlobalAlloc`
/// (nouveau bloc, copie, puis `dealloc` de l'ancien, effacé).
pub struct WipeOnFree<A>(A);

impl<A> WipeOnFree<A> {
    /// Enveloppe `inner`.
    pub const fn new(inner: A) -> Self {
        Self(inner)
    }
    /// L'allocateur enveloppé.
    pub const fn inner(&self) -> &A {
        &self.0
    }
}

// SAFETY : délègue l'allocation à `A` sans rien changer des blocs rendus ;
// `dealloc` reçoit un bloc vivant de `layout.size()` octets, qu'il est
// permis d'écrire avant de le rendre.
#[allow(unsafe_code)]
unsafe impl<A: core::alloc::GlobalAlloc> core::alloc::GlobalAlloc for WipeOnFree<A> {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        // SAFETY : mêmes exigences que l'appel reçu.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: core::alloc::Layout) -> *mut u8 {
        // SAFETY : mêmes exigences que l'appel reçu.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: core::alloc::Layout) {
        // SAFETY : `ptr` désigne un bloc vivant de `layout.size()` octets,
        // à nous jusqu'à ce qu'il soit rendu ; aucune autre référence ne
        // le vise. Aucune référence n'est créée : le bloc peut tenir des
        // octets non initialisés.
        unsafe { wipe_raw(ptr, layout.size()) };
        // SAFETY : `ptr` vient de `self.0` avec ce `layout`.
        unsafe { self.0.dealloc(ptr, layout) }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    /// Chaque début et chaque longueur, autour des mots : tout est nul, rien
    /// hors de la zone n'est touché.
    #[test]
    fn every_offset_and_length_is_wiped_exactly() {
        for start in 0..9 {
            for len in 0..40 {
                let mut buf = [0xEE_u8; 64];
                super::wipe(&mut buf[start..start + len]);
                for (i, &b) in buf.iter().enumerate() {
                    let inside = i >= start && i < start + len;
                    assert_eq!(b == 0, inside, "début {start}, longueur {len}, octet {i}");
                }
            }
        }
    }
}
