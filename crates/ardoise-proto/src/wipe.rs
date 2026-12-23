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
#[allow(unsafe_code)]
pub fn wipe(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY : `byte` vient d'une référence exclusive vivante, donc
        // valide, alignée et initialisée pour un `u8`.
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}
