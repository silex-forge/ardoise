//! CRC32C : valeurs publiques de la RFC 3720 (annexe B.4), valeur de
//! contrôle du catalogue de référence, et égalité de la version par
//! tables avec la version bit à bit sur toutes les découpes.

use ardoise_format::crc32c::{Crc32c, crc32c, crc32c_bitwise};

#[test]
fn check_value_123456789() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c_bitwise(b"123456789"), 0xE306_9283);
}

#[test]
fn empty_input_is_zero() {
    assert_eq!(crc32c(b""), 0);
}

#[test]
fn rfc3720_32_zero_bytes() {
    assert_eq!(crc32c(&[0u8; 32]), 0x8A91_36AA);
}

#[test]
fn rfc3720_32_ff_bytes() {
    assert_eq!(crc32c(&[0xFFu8; 32]), 0x62A8_AB43);
}

#[test]
fn rfc3720_incrementing() {
    let data: Vec<u8> = (0u8..32).collect();
    assert_eq!(crc32c(&data), 0x46DD_794E);
}

#[test]
fn rfc3720_decrementing() {
    let data: Vec<u8> = (0u8..32).rev().collect();
    assert_eq!(crc32c(&data), 0x113F_DB5C);
}

#[test]
fn rfc3720_iscsi_read_pdu() {
    // Commande READ du RFC 3720, B.4 : octets 0x01, 0xC0, … ; on la
    // recopie entière plutôt que de la reconstruire.
    let pdu: [u8; 48] = [
        0x01, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00,
        0x00, 0x18, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00,
    ];
    assert_eq!(crc32c(&pdu), 0xD996_3A56);
}

/// Générateur déterministe sans dépendance (xorshift64*).
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed | 1;
    (0..len)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect()
}

#[test]
fn table_equals_bitwise_on_every_length() {
    let len = if cfg!(miri) { 40 } else { 300 };
    let data = bytes(7, len);
    for n in 0..=len {
        assert_eq!(
            crc32c(&data[..n]),
            crc32c_bitwise(&data[..n]),
            "longueur {n}"
        );
    }
}

#[test]
fn streaming_equals_one_shot_on_every_split() {
    let data = bytes(11, if cfg!(miri) { 33 } else { 200 });
    let whole = crc32c(&data);
    for cut in 0..=data.len() {
        let mut c = Crc32c::new();
        c.update(&data[..cut]);
        c.update(&data[cut..]);
        assert_eq!(c.finish(), whole, "coupure {cut}");
    }
}

#[test]
fn single_bit_flip_changes_the_sum() {
    let data = bytes(3, 64);
    let base = crc32c(&data);
    for byte in 0..data.len() {
        for bit in 0..8 {
            let mut d = data.clone();
            d[byte] ^= 1 << bit;
            assert_ne!(crc32c(&d), base);
        }
    }
}

#[test]
fn a_sum_resumes_from_its_raw_state() {
    use ardoise_format::crc32c::Crc32c;
    let mut whole = Crc32c::new();
    whole.update(b"ardoise et ext4");
    assert_eq!(whole.state(), !whole.finish());
    // L'état d'une première somme, graine de la suivante.
    let mut first = Crc32c::new();
    first.update(b"ardoise ");
    let mut second = Crc32c::resume(first.state());
    second.update(b"et ext4");
    assert_eq!(second.finish(), whole.finish());
    assert_eq!(Crc32c::resume(u32::MAX).finish(), Crc32c::new().finish());
    // Valeur connue : la somme brute de « 123456789 » depuis 0xFFFFFFFF.
    let mut known = Crc32c::resume(u32::MAX);
    known.update(b"123456789");
    assert_eq!(known.state(), !0xE306_9283);
}
