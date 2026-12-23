//! Relecture de Silex 0.46.0 : un bloc rendu par l'allocateur d'`ardoised`
//! (`WipeOnFree`) est nul avant de quitter le service, agrandissements
//! compris ; aucun clair ne reste dans la mémoire libérée.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;

use ardoise_proto::WipeOnFree;

/// Sous `WipeOnFree` : note, pour chaque bloc rendu, s'il était nul.
struct Witness(Mutex<Vec<bool>>);

// SAFETY : délègue à `System` ; ne lit que des blocs vivants, avant de les
// rendre.
unsafe impl GlobalAlloc for Witness {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY : mêmes exigences que l'appel reçu.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY : `ptr` désigne un bloc vivant de `layout.size()` octets.
        let block = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
        let zero = block.iter().all(|&b| b == 0);
        self.0.lock().unwrap().push(zero);
        // SAFETY : `ptr` vient de `System.alloc` avec ce `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn every_freed_block_is_wiped_first() {
    let heap = WipeOnFree::new(Witness(Mutex::new(Vec::new())));
    let small = Layout::from_size_align(37, 1).unwrap();
    let large = Layout::from_size_align(4096, 8).unwrap();
    // SAFETY : chaque bloc est alloué, rempli dans ses bornes, puis rendu
    // une fois avec son `layout`.
    unsafe {
        for layout in [small, large] {
            let p = heap.alloc(layout);
            assert!(!p.is_null());
            std::ptr::write_bytes(p, 0xA5, layout.size());
            heap.dealloc(p, layout);
        }
        // Agrandi : l'ancien bloc rendu, effacé ; puis le nouveau.
        let p = heap.alloc(small);
        std::ptr::write_bytes(p, 0x5A, small.size());
        let q = heap.realloc(p, small, 8192);
        assert!(!q.is_null());
        assert!(
            (0..small.size()).all(|i| *q.add(i) == 0x5A),
            "contenu gardé"
        );
        heap.dealloc(q, Layout::from_size_align(8192, 1).unwrap());
    }
    let seen = heap_inner(&heap);
    assert_eq!(seen.len(), 4);
    assert!(seen.iter().all(|&zero| zero), "{seen:?}");
}

fn heap_inner(heap: &WipeOnFree<Witness>) -> Vec<bool> {
    heap.inner().0.lock().unwrap().clone()
}

/// Un bloc en partie non initialisé (capacité d'un `Vec` jamais remplie) :
/// effacé sans être lu ni vu par une référence (Miri le vérifie). Le
/// témoin ne lit le bloc qu'après l'effacement, nul de bout en bout.
#[test]
fn a_partly_uninitialised_block_is_wiped_without_being_read() {
    let heap = WipeOnFree::new(Witness(Mutex::new(Vec::new())));
    let layout = Layout::from_size_align(256, 8).unwrap();
    // SAFETY : bloc alloué, 16 octets écrits sur 256, puis rendu une fois.
    unsafe {
        let p = heap.alloc(layout);
        assert!(!p.is_null());
        std::ptr::write_bytes(p, 0xC3, 16);
        heap.dealloc(p, layout);
    }
    assert_eq!(heap_inner(&heap), [true]);
}
