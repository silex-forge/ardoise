# Jalon A.6 — instantanés

**Objectif :** livrer les feuillets que le nom annonce : instantanés en
lecture seule, libération selon la génération de naissance, listes de
blocs morts par instantané, envoi incrémental. Le format v2 les prépare
(objet 3, naissance dans chaque pointeur et étendue, conception Q-A4).

**Version :** → **0.8.0**. **Dépendances :** A.5 ; après l'étape 3 de
Silex (aucun client avant).

## Points à trancher avant de commencer

- Comptage de l'espace partagé entre instantanés et domaines (un bloc est
  compté au domaine qui l'a fait naître).
- Défragmentation et instantanés (la défragmentation casse le partage).
- Accélération matérielle de CRC32C (QO-5), si le noyau l'expose.
