//! kitty graphics protocol: escape sequences, Unicode placeholder cells, tmux passthrough. Pure.

use base64::Engine;

pub const PLACEHOLDER: char = '\u{10EEEE}';
pub const TABLE_LEN: usize = 297;

/// kitty's row/column diacritics (gen/rowcolumn-diacritics.txt): the n-th code point encodes the number n.
#[rustfmt::skip]
const DIACRITICS: [u32; 297] = [
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C,
    0x0350, 0x0351, 0x0352, 0x0357, 0x035B, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369,
    0x036A, 0x036B, 0x036C, 0x036D, 0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592,
    0x0593, 0x0594, 0x0595, 0x0597, 0x0598, 0x0599, 0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1,
    0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611, 0x0612, 0x0613, 0x0614, 0x0615,
    0x0616, 0x0617, 0x0657, 0x0658, 0x0659, 0x065A, 0x065B, 0x065D, 0x065E, 0x06D6, 0x06D7, 0x06D8,
    0x06D9, 0x06DA, 0x06DB, 0x06DC, 0x06DF, 0x06E0, 0x06E1, 0x06E2, 0x06E4, 0x06E7, 0x06E8, 0x06EB,
    0x06EC, 0x0730, 0x0732, 0x0733, 0x0735, 0x0736, 0x073A, 0x073D, 0x073F, 0x0740, 0x0741, 0x0743,
    0x0745, 0x0747, 0x0749, 0x074A, 0x07EB, 0x07EC, 0x07ED, 0x07EE, 0x07EF, 0x07F0, 0x07F1, 0x07F3,
    0x0816, 0x0817, 0x0818, 0x0819, 0x081B, 0x081C, 0x081D, 0x081E, 0x081F, 0x0820, 0x0821, 0x0822,
    0x0823, 0x0825, 0x0826, 0x0827, 0x0829, 0x082A, 0x082B, 0x082C, 0x082D, 0x0951, 0x0953, 0x0954,
    0x0F82, 0x0F83, 0x0F86, 0x0F87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17, 0x1A75, 0x1A76,
    0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F, 0x1B70, 0x1B71,
    0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1, 0x1DC3, 0x1DC4,
    0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5,
    0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF, 0x1DE0, 0x1DE1,
    0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5, 0x20D6, 0x20D7,
    0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0, 0x2DE1, 0x2DE2,
    0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC, 0x2DED, 0x2DEE,
    0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8, 0x2DF9, 0x2DFA,
    0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1, 0xA8E0, 0xA8E1,
    0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5, 0xA8E6, 0xA8E7, 0xA8E8, 0xA8E9, 0xA8EA, 0xA8EB, 0xA8EC, 0xA8ED,
    0xA8EE, 0xA8EF, 0xA8F0, 0xA8F1, 0xAAB0, 0xAAB2, 0xAAB3, 0xAAB7, 0xAAB8, 0xAABE, 0xAABF, 0xAAC1,
    0xFE20, 0xFE21, 0xFE22, 0xFE23, 0xFE24, 0xFE25, 0xFE26, 0x10A0F, 0x10A38, 0x1D185, 0x1D186, 0x1D187,
    0x1D188, 0x1D189, 0x1D1AA, 0x1D1AB, 0x1D1AC, 0x1D1AD, 0x1D242, 0x1D243, 0x1D244,
];

pub fn diacritic(n: usize) -> Option<char> {
    DIACRITICS.get(n).and_then(|c| char::from_u32(*c))
}

/// One placeholder cell: which row and column of the image it shows. None outside the table.
pub fn cell_symbol(row: usize, col: usize) -> Option<String> {
    let (r, c) = (diacritic(row)?, diacritic(col)?);
    let mut s = String::with_capacity(12);
    s.push(PLACEHOLDER);
    s.push(r);
    s.push(c);
    Some(s)
}

/// tmux passthrough: ESC P tmux; <seq with every ESC doubled> ESC \
pub fn tmux_wrap(seq: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(seq.len() + 16);
    out.extend_from_slice(b"\x1bPtmux;");
    for b in seq {
        if *b == 0x1b {
            out.push(0x1b);
        }
        out.push(*b);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

fn emit(out: &mut Vec<u8>, seq: &[u8], tmux: bool) {
    if tmux {
        out.extend_from_slice(&tmux_wrap(seq));
    } else {
        out.extend_from_slice(seq);
    }
}

/// Upload an RGBA image and create its virtual placement of `cols` x `rows` cells (shown through placeholder
/// cells). Sending an id again replaces the image.
pub fn transmit(id: u8, w: u32, h: u32, cols: u16, rows: u16, rgba: &[u8], tmux: bool) -> Vec<u8> {
    // small images (strip tiles, resent every second) are worth the best compression; big ones must stay fast
    let level = if rgba.len() <= 128 * 1024 { 9 } else { 3 };
    let z = miniz_oxide::deflate::compress_to_vec_zlib(rgba, level);
    let b64 = base64::engine::general_purpose::STANDARD.encode(z);
    let chunks: Vec<&[u8]> = if b64.is_empty() { vec![&[][..]] } else { b64.as_bytes().chunks(4096).collect() };
    let mut out = Vec::with_capacity(b64.len() + 64 * chunks.len());
    for (i, c) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        let mut seq = if i == 0 {
            format!("\x1b_Ga=T,U=1,f=32,o=z,q=2,i={id},s={w},v={h},c={cols},r={rows},m={more};").into_bytes()
        } else {
            format!("\x1b_Gm={more};").into_bytes()
        };
        seq.extend_from_slice(c);
        seq.extend_from_slice(b"\x1b\\");
        emit(&mut out, &seq, tmux);
    }
    out
}

pub fn delete(id: u8, tmux: bool) -> Vec<u8> {
    let mut out = Vec::new();
    emit(&mut out, format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").as_bytes(), tmux);
    out
}

/// Remove every image we may have uploaded. `d=A` would not do: it skips virtual placements, so the image
/// data would stay in the terminal's memory. Each possible id is deleted by number instead.
pub fn delete_all(tmux: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for id in 1..=255u8 {
        out.extend_from_slice(&delete(id, tmux));
    }
    out
}

/// "Can you draw images?" followed by a device-attributes request every terminal answers.
pub const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";

pub fn query_ok(reply: &[u8]) -> bool {
    reply.windows(9).any(|w| w == b"_Gi=31;OK")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes zlib cannot shrink (xorshift), so the output needs several chunks.
    fn incompressible(n: usize) -> Vec<u8> {
        let mut x = 0x2545_F491u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 16) as u8
            })
            .collect()
    }

    #[test]
    fn diacritics_table() {
        assert_eq!(diacritic(0), Some('\u{0305}'));
        assert_eq!(diacritic(1), Some('\u{030D}'));
        assert_eq!(diacritic(2), Some('\u{030E}'));
        assert_eq!(diacritic(3), Some('\u{0310}'));
        assert!(diacritic(TABLE_LEN - 1).is_some());
        assert_eq!(diacritic(TABLE_LEN), None);
        let all: Vec<char> = (0..TABLE_LEN).filter_map(diacritic).collect();
        assert_eq!(all.len(), 297);
        assert!(all.windows(2).all(|w| w[0] < w[1]));
    }
    #[test]
    fn cell_symbol_shape() {
        assert_eq!(cell_symbol(1, 0).as_deref(), Some("\u{10EEEE}\u{030D}\u{0305}"));
    }
    #[test]
    fn cell_symbol_out_of_table() {
        assert_eq!(cell_symbol(TABLE_LEN, 0), None);
        assert_eq!(cell_symbol(0, TABLE_LEN), None);
    }
    #[test]
    fn tmux_wrap_doubles_esc() {
        assert_eq!(tmux_wrap(b"\x1b_Gq=2\x1b\\"), b"\x1bPtmux;\x1b\x1b_Gq=2\x1b\x1b\\\x1b\\".to_vec());
    }
    #[test]
    fn transmit_small_is_one_chunk() {
        let out = String::from_utf8(transmit(7, 2, 1, 3, 4, &[0u8; 8], false)).unwrap();
        assert!(out.starts_with("\x1b_Ga=T,U=1,f=32,o=z,q=2,i=7,s=2,v=1,c=3,r=4,m=0;"), "{out:?}");
        assert!(out.ends_with("\x1b\\"));
        assert_eq!(out.matches("\x1b_G").count(), 1);
    }
    #[test]
    fn transmit_round_trips_and_chunks() {
        let rgba = incompressible(40_000);
        let out = String::from_utf8(transmit(1, 100, 100, 10, 5, &rgba, false)).unwrap();
        let chunks: Vec<&str> = out.split("\x1b\\").filter(|c| !c.is_empty()).collect();
        assert!(chunks.len() > 1);
        assert!(chunks[0].contains(",m=1;"));
        assert!(chunks[1].starts_with("\x1b_Gm="));
        assert!(chunks.last().unwrap().starts_with("\x1b_Gm=0;"));
        assert!(chunks.iter().all(|c| c.split_once(';').unwrap().1.len() <= 4096));
        let b64: String = chunks.iter().map(|c| c.split_once(';').unwrap().1).collect();
        let z = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).unwrap();
        assert_eq!(miniz_oxide::inflate::decompress_to_vec_zlib(&z).unwrap(), rgba);
    }
    #[test]
    fn transmit_in_tmux_wraps_every_chunk() {
        let rgba = incompressible(40_000);
        let out = transmit(1, 100, 100, 10, 5, &rgba, true);
        let n = out.windows(7).filter(|w| *w == b"\x1bPtmux;").count();
        let plain = transmit(1, 100, 100, 10, 5, &rgba, false);
        assert_eq!(n, plain.windows(3).filter(|w| *w == b"\x1b_G").count());
    }
    #[test]
    fn delete_sequences() {
        assert_eq!(delete(9, false), b"\x1b_Ga=d,d=I,i=9,q=2\x1b\\".to_vec());
        // d=A leaves virtual placements (and so their image data) alone: every id is deleted by number
        let all = String::from_utf8(delete_all(false)).unwrap();
        assert_eq!(all.matches("a=d,d=I,i=").count(), 255);
        assert!(all.starts_with("\x1b_Ga=d,d=I,i=1,q=2\x1b\\"));
        assert!(all.ends_with("\x1b_Ga=d,d=I,i=255,q=2\x1b\\"));
        assert!(!all.contains("d=A"));
        assert!(delete_all(true).starts_with(b"\x1bPtmux;"));
    }
    #[test]
    fn query_reply() {
        assert!(query_ok(b"\x1b_Gi=31;OK\x1b\\\x1b[?62c"));
        assert!(!query_ok(b"\x1b[?62c"));
    }
}
