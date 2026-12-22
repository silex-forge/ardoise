//! Propriétés, fuzzing déterministe d'images hostiles et mesures d'Ardoise,
//! sur l'hôte. Banc de développement : une panique y est la façon d'un cas
//! d'échouer (le banc l'attrape et affiche la graine).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

pub mod blocs;
pub mod chiffre;
pub mod derive;
pub mod foreign;
pub mod layout;
pub mod mutate;
pub mod rng;
pub mod targets;
pub mod tree;
pub mod vectors;
