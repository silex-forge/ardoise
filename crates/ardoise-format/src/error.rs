//! Erreurs de décodage et de validation du format.

/// Une règle du format v2 n'est pas respectée.
///
/// Chaque variante désigne une règle de la conception (section 5) ; aucune
/// ne porte de donnée lue sur le disque, pour rester `Copy` et comparable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatError {
    /// Lecture au-delà de la structure.
    Truncated,
    /// Un champ réservé n'est pas nul.
    NonZeroReserved,
    /// Signature du superbloc inconnue.
    BadMagic,
    /// Version du format autre que 2 (le montage refuse alors le volume).
    BadVersion,
    /// Algorithme de somme inconnu.
    BadChecksumAlgorithm,
    /// Taille de bloc différente de 4 096.
    BadBlockSize,
    /// Fonction incompatible inconnue (le montage refuse alors le volume).
    UnknownFeatures,
    /// Nombre de copies des métadonnées différent de 1.
    BadMetadataCopies,
    /// Case du superbloc incohérente avec la génération ou la position.
    BadSlot,
    /// Copie (primaire, miroir) incohérente avec la position.
    BadCopy,
    /// Taille du volume hors bornes ou plus grande que la partition.
    BadVolumeSize,
    /// Génération nulle.
    BadGeneration,
    /// Prochain identifiant d'objet hors bornes.
    BadNextObject,
    /// Réserve plus grande que la moitié du volume.
    BadReservedBlocks,
    /// Blocs utilisés plus nombreux que le volume.
    BadUsedBlocks,
    /// Somme du superbloc fausse.
    BadSuperblockChecksum,
    /// Somme d'un bloc désigné fausse.
    BadChecksum,
    /// Bits hauts d'une somme non nuls (algorithme 1).
    BadChecksumHigh,
    /// Pointeur de bloc 0 avec d'autres champs non nuls.
    BadPointer,
    /// Pointeur nul là où un bloc est exigé.
    MissingPointer,
    /// Bloc désigné hors du volume ou sur un superbloc.
    PointerOutOfVolume,
    /// Genre de bloc inattendu.
    BadKind,
    /// Niveau inattendu.
    BadLevel,
    /// Génération de naissance nulle, postérieure à la génération montée ou
    /// à la naissance du bloc qui contient le pointeur.
    BadBirth,
    /// En-tête de nœud en désaccord avec son pointeur ou son objet.
    HeaderMismatch,
    /// Genre d'objet inconnu ou inattendu.
    BadObjectKind,
    /// Rangement inconnu ou incompatible avec le genre d'objet.
    BadStorage,
    /// Drapeaux inconnus.
    BadFlags,
    /// Taille incompatible avec le rangement ou les limites.
    BadSize,
    /// Modification antérieure à la création.
    BadTimes,
    /// Parent incompatible avec l'objet.
    BadParent,
    /// Étendue mal formée (longueur, drapeaux).
    BadExtent,
    /// Étendue hors du volume ou sur un superbloc.
    ExtentOutOfVolume,
    /// Étendues qui se chevauchent ou ne sont pas triées.
    ExtentsOverlap,
    /// Étendue au-delà de la taille du fichier.
    ExtentBeyondSize,
    /// Nombre d'entrées incohérent ou hors bornes.
    BadEntryCount,
    /// Clés non strictement croissantes.
    KeysOutOfOrder,
    /// Clé hors de l'intervalle donné par le parent, ou première clé d'un
    /// sous-arbre différente de la clé qui le désigne.
    KeyOutOfBounds,
    /// Nom invalide.
    BadName,
    /// Identifiant d'objet hors bornes ou réservé.
    BadObjectId,
    /// Genre de domaine inconnu.
    BadDomainKind,
    /// Chiffrement de domaine inconnu, ou version de clé sans chiffrement.
    UnknownCipher,
    /// Table des clés mal formée (0.19.0) : genre d'emplacement inconnu,
    /// octet réservé non nul, versions différentes ; ou table présente sans
    /// la fonction de chiffrement, absente avec elle.
    BadKeyTable,
    /// Objet chiffré dans un domaine qui ne chiffre pas, ou objet en clair
    /// dans un domaine qui chiffre (0.19.0).
    CipherMismatch,
    /// Nœud daté (drapeau 1) sur un volume sans la fonction des dates
    /// (0.20.0).
    DatesWithoutFeature,
    /// Usage d'un domaine au-delà de sa limite.
    DomainOverLimit,
    /// Domaine 0 autre que le système (genre, identité 0, sans limite), ou
    /// domaine système ailleurs qu'en 0.
    BadSystemDomain,
    /// Entrées trop grandes pour un nœud (encodage).
    NodeOverflow,
    /// Bloc atteint deux fois depuis le superbloc (vérification complète).
    SharedBlock,
    /// Objet de la table qu'aucun dossier n'atteint depuis la racine, ou
    /// désigné par plusieurs entrées.
    OrphanObject,
    /// Objet désigné par une entrée de dossier mais absent de la table.
    MissingObject,
    /// Carte d'espace différente des blocs atteints.
    SpaceMapMismatch,
    /// Blocs comptés différents des blocs réels (objet ou domaine).
    UsageMismatch,
    /// Nombre d'entrées d'un dossier différent de sa taille.
    EntryCountMismatch,
    /// Domaine inexistant.
    UnknownDomain,
}
