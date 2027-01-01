use super::*;
use crate::util::encoding::{hex, unhex as try_unhex};

fn unhex(s: &str) -> Vec<u8> {
    try_unhex(s).unwrap()
}

#[test]
fn sha256_matches_fips_180_vectors() {
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn aes_rejects_invalid_key_lengths() {
    for len in [0usize, 1, 15, 17, 23, 25, 31, 33, 64] {
        let key = vec![0u8; len];
        assert!(Aes::new(&key).is_none(), "expected None for len={len}");
    }
    for len in [16usize, 24, 32] {
        let key = vec![0u8; len];
        assert!(Aes::new(&key).is_some(), "expected Some for len={len}");
    }
}

#[test]
fn aes256_matches_fips_197_vector() {
    let key: [u8; 32] = unhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
        .try_into()
        .unwrap();
    let aes = Aes::new(&key).unwrap();
    let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
        .try_into()
        .unwrap();
    aes.encrypt_block(&mut b);
    assert_eq!(hex(&b), "8ea2b7ca516745bfeafc49904b496089");
    aes.decrypt_block(&mut b);
    assert_eq!(hex(&b), "00112233445566778899aabbccddeeff");
}

#[test]
fn aes128_matches_fips_197_vector() {
    let aes = Aes::new(&unhex("000102030405060708090a0b0c0d0e0f")).unwrap();
    let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
        .try_into()
        .unwrap();
    aes.encrypt_block(&mut b);
    assert_eq!(hex(&b), "69c4e0d86a7b0430d8cdb78070b4c55a");
    aes.decrypt_block(&mut b);
    assert_eq!(hex(&b), "00112233445566778899aabbccddeeff");
    // FIPS 197 C.2 (AES-192) too, for the key schedule's middle case.
    let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
        .try_into()
        .unwrap();
    Aes::new(&unhex("000102030405060708090a0b0c0d0e0f1011121314151617"))
        .unwrap()
        .encrypt_block(&mut b);
    assert_eq!(hex(&b), "dda97ca4864cdfe06eaf70a0ec0d7191");
}

#[test]
fn gcm_matches_the_gcm_specs_test_cases() {
    // McGrew & Viega, "The Galois/Counter Mode of Operation", test cases 1, 2 and 4.
    let zero = Aes::new(&[0u8; 16]).unwrap();
    assert_eq!(
        hex(&zero.gcm_seal(&[0; 12], &[], &[])),
        "58e2fccefa7e3061367f1d57a4e7455a"
    );
    assert_eq!(
        hex(&zero.gcm_seal(&[0; 12], &[], &[0; 16])),
        "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf"
    );
    let aes = Aes::new(&unhex("feffe9928665731c6d6a8f9467308308")).unwrap();
    let iv: [u8; 12] = unhex("cafebabefacedbaddecaf888").try_into().unwrap();
    let pt = unhex(
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
    );
    let aad = unhex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let sealed = aes.gcm_seal(&iv, &aad, &pt);
    assert_eq!(
        hex(&sealed),
        "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47"
    );
    assert_eq!(aes.gcm_open(&iv, &aad, &sealed).unwrap(), pt);
    let mut bad = sealed.clone();
    bad[3] ^= 1;
    assert!(aes.gcm_open(&iv, &aad, &bad).is_none());
    assert!(aes.gcm_open(&iv, b"other", &sealed).is_none());
}

#[test]
fn hmac_sha256_matches_rfc_4231() {
    assert_eq!(
        hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Test case 6: a key longer than the block is hashed first.
    assert_eq!(
        hex(&hmac_sha256(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

#[test]
fn aes256_cbc_matches_sp800_38a_vector() {
    // NIST SP 800-38A F.2.5 (CBC-AES256), with the IV folded into the first block
    // since Photon's IV is zero.
    let key: [u8; 32] = unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
        .try_into()
        .unwrap();
    let iv = unhex("000102030405060708090a0b0c0d0e0f");
    let mut pt = unhex("6bc1bee22e409f96e93d7e117393172a");
    for i in 0..16 {
        pt[i] ^= iv[i];
    }
    let ct = Aes::new(&key).unwrap().encrypt_cbc(&pt);
    assert_eq!(hex(&ct[..16]), "f58c4c04d6e5f1ba779eabfb5f7bfbd6");
    assert_eq!(Aes::new(&key).unwrap().decrypt_cbc(&ct).unwrap(), pt);
}

#[test]
fn cbc_round_trips_every_length_and_rejects_bad_padding() {
    let key = [7u8; 32];
    let aes = Aes::new(&key).unwrap();
    for n in 0..70 {
        let data: Vec<u8> = (0..n as u8).collect();
        let ct = aes.encrypt_cbc(&data);
        assert_eq!(ct.len(), (n / 16 + 1) * 16);
        assert_eq!(aes.decrypt_cbc(&ct).unwrap(), data);
    }
    assert!(aes.decrypt_cbc(&[0u8; 15]).is_none());
    assert!(
        Aes::new(&[8u8; 32])
            .unwrap()
            .decrypt_cbc(&aes.encrypt_cbc(b"hello"))
            .is_none_or(|v| v != b"hello")
    );
}

#[test]
fn aes256_cbc_iv_matches_sp800_38a_and_round_trips() {
    let key: [u8; 32] = unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
        .try_into()
        .unwrap();
    let iv: [u8; 16] = unhex("000102030405060708090a0b0c0d0e0f")
        .try_into()
        .unwrap();
    let pt = unhex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
    let aes = Aes::new(&key).unwrap();
    let ct = aes.encrypt_cbc_iv(&iv, &pt);
    assert_eq!(
        hex(&ct[..32]),
        "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d"
    );
    assert_eq!(aes.decrypt_cbc_iv(&iv, &ct).unwrap(), pt);
    let wrong_iv = [0xFFu8; 16];
    assert_ne!(aes.decrypt_cbc_iv(&wrong_iv, &ct), Some(pt));
    assert!(aes.decrypt_cbc_iv(&iv, &ct[..15]).is_none());
}

#[test]
fn sha1_matches_fips_180_vectors() {
    assert_eq!(
        hex(&sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(
        hex(&sha1(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );
}

#[test]
fn md5_matches_rfc_1321() {
    assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        md5_hex(b"message digest"),
        "f96b697d7cb7938d525a2f31aaf161d0"
    );
    assert_eq!(
        md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
        "c3fcd3d76192e4007dfb496cca67e13b"
    );
    assert_eq!(
        md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
        "d174ab98d277d9f5a5611c2c9f419d9f"
    );
    assert_eq!(
        md5_hex(
            b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
        ),
        "57edf4a22be3c955ac49da2e2107b67a"
    );
    assert_eq!(md5_hex(&[b'a'; 1000]), "cabe45dcc9ae5b66ba86600cca6b8ba8");
}

#[test]
fn md5_boundary_lengths_and_64kb_match_reference() {
    fn md5_ref(data: &[u8]) -> String {
        let mut msg = data.to_vec();
        let bits = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bits.to_le_bytes());
        let mut state = [0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32];
        for block in msg.chunks(64) {
            let mut arr = [0u8; 64];
            arr.copy_from_slice(block);
            md5_compress(&mut state, &arr);
        }
        state
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    for len in [0usize, 1, 55, 56, 63, 64, 65, 119, 120, 128, 65_536] {
        let buf: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
        assert_eq!(md5_hex(&buf), md5_ref(&buf), "len={len}");
    }
}

#[test]
fn md5_reader_matches_md5_hex_and_enforces_limit() {
    for len in [0usize, 1, 55, 56, 63, 64, 65, 119, 120, 128, 65_536, 70_000] {
        let buf: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
        assert_eq!(
            md5_hex_reader(std::io::Cursor::new(&buf), len as u64).unwrap(),
            md5_hex(&buf),
            "len={len}"
        );
    }
    let sample = vec![0x42u8; 65_537];
    let err = md5_reader(std::io::Cursor::new(&sample), 65_536).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    let err = md5_hex_reader(std::io::Cursor::new(&sample), 65_536).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn aes_mul_tables_match_gmul_for_all_bytes() {
    fn gmul_ref(mut a: u8, mut b: u8) -> u8 {
        let mut p = 0u8;
        while b != 0 {
            if b & 1 != 0 {
                p ^= a;
            }
            a = (a << 1) ^ if a & 0x80 != 0 { 0x1B } else { 0 };
            b >>= 1;
        }
        p
    }
    for i in 0..=u8::MAX {
        let idx = i as usize;
        assert_eq!(MUL9[idx], gmul_ref(i, 9), "MUL9[{i}]");
        assert_eq!(MUL11[idx], gmul_ref(i, 11), "MUL11[{i}]");
        assert_eq!(MUL13[idx], gmul_ref(i, 13), "MUL13[{i}]");
        assert_eq!(MUL14[idx], gmul_ref(i, 14), "MUL14[{i}]");
    }
}

#[test]
fn aes_round_trips_all_key_sizes_and_lengths() {
    let keys: [&[u8]; 3] = [&[0x11u8; 16], &[0x22u8; 24], &[0x33u8; 32]];
    let iv = [0x44u8; 16];
    for key in keys {
        let aes = Aes::new(key).unwrap();
        let mut blk = [0xA5u8; 16];
        let orig = blk;
        aes.encrypt_block(&mut blk);
        aes.decrypt_block(&mut blk);
        assert_eq!(blk, orig);
        for len in [0usize, 16, 23, 65_536] {
            let data: Vec<u8> = (0..len).map(|i| (i * 29 + 7) as u8).collect();
            let ct = aes.encrypt_cbc_iv(&iv, &data);
            let Some(pt) = aes.decrypt_cbc_iv(&iv, &ct) else {
                panic!("cbc decrypt failed for key_len={} len={len}", key.len());
            };
            assert_eq!(pt, data);
        }
    }
}

#[test]
fn gf128_shoup_matches_bit_by_bit_reference() {
    let xs = [
        0u128,
        1,
        1u128 << 127,
        u128::MAX,
        0x0123_4567_89ab_cdef_fedc_ba98_7654_3210,
        0x8000_0000_0000_0000_0000_0000_0000_0001,
        0xaaaa_5555_aaaa_5555_5555_aaaa_5555_aaaa,
    ];
    let hs = [
        0u128,
        1,
        1u128 << 127,
        u128::MAX,
        0x66e9_4bd4_ef8a_2c3b_884c_fa59_ca34_2b2e,
        0xb83b_5337_08bf_535d_0aa6_e529_80d5_3b78,
    ];
    for h in hs {
        let table = gf128_shoup_table(h);
        for x in xs {
            assert_eq!(
                gf128_mul_shoup(x, &table),
                gf128_mul(x, h),
                "x={x:#x} h={h:#x}"
            );
        }
    }
}

#[test]
fn gcm_multi_kb_and_non_aligned_round_trip() {
    let aes = Aes::new(&[0x5Au8; 32]).unwrap();
    let iv = [0x01u8; 12];
    for (aad_len, pt_len) in [(0usize, 0usize), (13, 17), (16, 4096), (37, 8193)] {
        let aad: Vec<u8> = (0..aad_len).map(|i| (i * 11) as u8).collect();
        let pt: Vec<u8> = (0..pt_len).map(|i| (i * 17 + 3) as u8).collect();
        let sealed = aes.gcm_seal(&iv, &aad, &pt);
        let Some(opened) = aes.gcm_open(&iv, &aad, &sealed) else {
            panic!("gcm open failed for aad={aad_len} pt={pt_len}");
        };
        assert_eq!(opened, pt);
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x80;
        assert!(aes.gcm_open(&iv, &aad, &tampered).is_none());
    }
}

#[test]
fn sign_hs256_jwt_produces_verifiable_header_payload_and_sig() {
    use crate::util::encoding::{base64_decode, base64url};
    use crate::util::json::Json;

    let payload = Json::obj(vec![("sub", Json::str("alice")), ("iat", Json::int(1))]);
    let key = b"test-secret";
    let jwt = sign_hs256_jwt(&payload, key);
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header_bytes = base64_decode(parts[0]).unwrap();
    let header = Json::parse(std::str::from_utf8(&header_bytes).unwrap()).unwrap();
    assert_eq!(header.get_str("alg"), Some("HS256"));
    assert_eq!(header.get_str("typ"), Some("JWT"));
    let payload_bytes = base64_decode(parts[1]).unwrap();
    let decoded = Json::parse(std::str::from_utf8(&payload_bytes).unwrap()).unwrap();
    assert_eq!(decoded.get_str("sub"), Some("alice"));
    assert_eq!(decoded.get("iat").as_i64(), Some(1));
    let expected_sig = base64url(&hmac_sha256(
        key,
        format!("{}.{}", parts[0], parts[1]).as_bytes(),
    ));
    assert_eq!(parts[2], expected_sig);
}

#[test]
fn gcm_seal_empty_and_256b_round_trip() {
    let aes = Aes::new(&[0x3Cu8; 32]).unwrap();
    let iv = [0x11u8; 12];
    let aad = b"hdr";
    for pt in [Vec::new(), (0u8..=255).collect::<Vec<u8>>()] {
        let sealed = aes.gcm_seal(&iv, aad, &pt);
        assert_eq!(sealed.len(), pt.len() + 16);
        assert_eq!(aes.gcm_open(&iv, aad, &sealed), Some(pt));
    }
}

#[test]
fn shift_rows_matches_formula_and_inverts() {
    let orig: [u8; 16] = std::array::from_fn(|i| i as u8);
    let mut expected = [0u8; 16];
    for c in 0..4 {
        for r in 0..4 {
            expected[c * 4 + r] = orig[((c + r) % 4) * 4 + r];
        }
    }
    let mut got = orig;
    shift_rows(&mut got);
    assert_eq!(got, expected);
    inv_shift_rows(&mut got);
    assert_eq!(got, orig);
}
