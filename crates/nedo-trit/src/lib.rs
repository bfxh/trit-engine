//! NeDO checkpoint -> multi-trit digit-plane packer, using trit-core's 5-trits/byte codec.
//!
//! NTP v1 container:
//!   magic b"NTRP", u32 version=1, u32 planes p, u32 tensor_count
//!   per tensor:
//!     u8 kind (0 = row-scaled ternary matrix, 1 = dense f16)
//!     u16 name_len, name bytes
//!     u8 ndim, u32 dims[ndim]
//!     kind 0: rows * f16 scales, u32 payload_len, payload bytes (trit-core pack, 5 trits/byte)
//!             digit order: ((row * cols + col) * p + k), balanced trit at 3^k
//!     kind 1: numel * f16
//!   trailing u64 FNV-1a of every preceding byte.

use std::env;
use std::fs;
use std::path::Path;

pub mod api;
mod infer;
mod pack;
mod rollout;

use pack::{Ternary, pack, unpack_canonical};

const RAW_MAGIC: &[u8; 8] = b"NEDOF32\0";
const NTP_MAGIC: &[u8; 4] = b"NTRP";

const KIND_MATRIX: u8 = 0;
const KIND_DENSE: u8 = 1;

struct Tensor {
    name: String,
    shape: Vec<usize>,
    data: Vec<f32>,
}

fn read_u16(data: &[u8], at: &mut usize) -> u16 {
    let v = u16::from_le_bytes([data[*at], data[*at + 1]]);
    *at += 2;
    v
}
fn read_u32(data: &[u8], at: &mut usize) -> u32 {
    let v = u32::from_le_bytes([data[*at], data[*at + 1], data[*at + 2], data[*at + 3]]);
    *at += 4;
    v
}
fn read_f32(data: &[u8], at: &mut usize) -> f32 {
    let v = f32::from_le_bytes([data[*at], data[*at + 1], data[*at + 2], data[*at + 3]]);
    *at += 4;
    v
}
fn read_bytes<'a>(data: &'a [u8], at: &mut usize, n: usize) -> &'a [u8] {
    let s = &data[*at..*at + n];
    *at += n;
    s
}
fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn push_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn read_raw(path: &Path) -> Vec<Tensor> {
    let data = fs::read(path).expect("read raw");
    assert_eq!(&data[..8], RAW_MAGIC, "bad raw magic");
    let mut at = 8;
    let count = read_u32(&data, &mut at) as usize;
    let mut tensors = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len = read_u16(&data, &mut at) as usize;
        let name = String::from_utf8(read_bytes(&data, &mut at, name_len).to_vec()).unwrap();
        let ndim = data[at] as usize;
        at += 1;
        let mut shape = Vec::with_capacity(ndim);
        for _ in 0..ndim {
            shape.push(read_u32(&data, &mut at) as usize);
        }
        let numel: usize = shape.iter().product::<usize>().max(1);
        // scalar tensors (ndim == 0) are rare here; numel would be 1
        let mut vals = Vec::with_capacity(numel);
        for _ in 0..numel {
            vals.push(read_f32(&data, &mut at));
        }
        tensors.push(Tensor {
            name,
            shape,
            data: vals,
        });
    }
    assert_eq!(at, data.len(), "trailing bytes in raw export");
    tensors
}

fn write_raw(path: &Path, tensors: &[Tensor]) {
    let mut out = Vec::new();
    out.extend_from_slice(RAW_MAGIC);
    push_u32(&mut out, tensors.len() as u32);
    for t in tensors {
        push_u16(&mut out, t.name.len() as u16);
        out.extend_from_slice(t.name.as_bytes());
        out.push(t.shape.len() as u8);
        for &d in &t.shape {
            push_u32(&mut out, d as u32);
        }
        for &v in &t.data {
            push_f32(&mut out, v);
        }
    }
    fs::write(path, out).expect("write raw");
}

// ---------- IEEE 754 binary16 helpers ----------
fn f32_to_f16(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    let mant = bits & 0x7f_ffff;
    if exp > 15 {
        return sign | 0x7c00;
    }
    if exp >= -14 {
        let mut he = (exp + 15) as u16;
        let mut hm = (mant >> 13) as u16;
        let rem = mant & 0x1fff;
        if rem > 0x1000 || (rem == 0x1000 && (hm & 1) == 1) {
            hm += 1;
            if hm == 0x400 {
                hm = 0;
                he += 1;
                if he >= 31 {
                    return sign | 0x7c00;
                }
            }
        }
        return sign | (he << 10) | hm;
    }
    if exp < -24 {
        return sign;
    }
    // subnormal: implicit leading 1 at bit 23
    let full = mant | 0x80_0000;
    let shift = (-14 - exp) as u32 + 13;
    let mut hm = (full >> shift) as u16;
    let rem_mask = (1u32 << shift) - 1;
    let rem = full & rem_mask;
    let halfway = 1u32 << (shift - 1);
    if rem > halfway || (rem == halfway && (hm & 1) == 1) {
        hm += 1;
    }
    sign | hm
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = -14i32;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

// ---------- balanced ternary digits ----------
fn balanced_digits(mut q: i32, p: u32) -> Vec<i32> {
    let mut ds = Vec::with_capacity(p as usize);
    for _ in 0..p {
        let mut d = q.rem_euclid(3);
        if d == 2 {
            d = -1;
        }
        ds.push(d);
        q = (q - d) / 3;
    }
    assert_eq!(q, 0, "q out of representable range");
    ds
}

fn ternary_of(d: i32) -> Ternary {
    match d {
        -1 => Ternary::False,
        0 => Ternary::Unknown,
        1 => Ternary::True,
        _ => unreachable!(),
    }
}

fn is_matrix(t: &Tensor) -> bool {
    t.shape.len() == 2 && t.name.ends_with(".weight")
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

struct Stats {
    trit_bytes: usize,
    scale_bytes: usize,
    dense_bytes: usize,
    matrices: usize,
    dense: usize,
    nonzero_digits: usize,
    total_digits: usize,
}

fn pack_ntp(tensors: &[Tensor], p: u32) -> (Vec<u8>, Stats) {
    assert!((1..=7).contains(&p), "planes must be 1..=7");
    let maxmag = (3i64.pow(p) - 1) / 2;
    let mut out = Vec::new();
    out.extend_from_slice(NTP_MAGIC);
    push_u32(&mut out, 1);
    push_u32(&mut out, p);
    push_u32(&mut out, tensors.len() as u32);
    let mut st = Stats {
        trit_bytes: 0,
        scale_bytes: 0,
        dense_bytes: 0,
        matrices: 0,
        dense: 0,
        nonzero_digits: 0,
        total_digits: 0,
    };
    for t in tensors {
        let matrix = is_matrix(t);
        out.push(if matrix { KIND_MATRIX } else { KIND_DENSE });
        push_u16(&mut out, t.name.len() as u16);
        out.extend_from_slice(t.name.as_bytes());
        out.push(t.shape.len() as u8);
        for &d in &t.shape {
            push_u32(&mut out, d as u32);
        }
        if matrix {
            st.matrices += 1;
            let (rows, cols) = (t.shape[0], t.shape[1]);
            let mut trits = Vec::with_capacity(rows * cols * p as usize);
            for r in 0..rows {
                let row = &t.data[r * cols..(r + 1) * cols];
                let maxabs = row.iter().fold(0.0f32, |m, &w| m.max(w.abs()));
                let scale = if maxabs > 0.0 {
                    maxabs / maxmag as f32
                } else {
                    0.0
                };
                push_u16(&mut out, f32_to_f16(scale));
                st.scale_bytes += 2;
                for &w in row {
                    let q = if scale > 0.0 {
                        ((w / scale).round() as i32).clamp(-(maxmag as i32), maxmag as i32)
                    } else {
                        0
                    };
                    for d in balanced_digits(q, p) {
                        if d != 0 {
                            st.nonzero_digits += 1;
                        }
                        st.total_digits += 1;
                        trits.push(ternary_of(d));
                    }
                }
            }
            let payload = pack(&trits);
            assert_eq!(payload.len(), trits.len().div_ceil(5));
            push_u32(&mut out, payload.len() as u32);
            out.extend_from_slice(&payload);
            st.trit_bytes += payload.len();
        } else {
            st.dense += 1;
            for &v in &t.data {
                push_u16(&mut out, f32_to_f16(v));
                st.dense_bytes += 2;
            }
        }
    }
    let checksum = fnv1a64(&out);
    out.extend_from_slice(&checksum.to_le_bytes());
    (out, st)
}

fn unpack_ntp(bytes: &[u8]) -> Vec<Tensor> {
    assert!(
        bytes.len() >= 8 && &bytes[..4] == NTP_MAGIC,
        "bad NTP magic"
    );
    let body = &bytes[..bytes.len() - 8];
    let want = u64::from_le_bytes(bytes[bytes.len() - 8..].try_into().unwrap());
    assert_eq!(fnv1a64(body), want, "NTP checksum mismatch");
    let mut at = 4usize;
    let version = read_u32(body, &mut at);
    assert_eq!(version, 1, "unsupported NTP version");
    let p = read_u32(body, &mut at);
    let count = read_u32(body, &mut at) as usize;
    let maxmag = (3i64.pow(p) - 1) / 2;
    let mut tensors = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = body[at];
        at += 1;
        let name_len = read_u16(body, &mut at) as usize;
        let name = String::from_utf8(read_bytes(body, &mut at, name_len).to_vec()).unwrap();
        let ndim = body[at] as usize;
        at += 1;
        let mut shape = Vec::with_capacity(ndim);
        for _ in 0..ndim {
            shape.push(read_u32(body, &mut at) as usize);
        }
        let numel: usize = shape.iter().product::<usize>().max(1);
        let data = match kind {
            KIND_MATRIX => {
                assert_eq!(shape.len(), 2, "matrix tensor must be 2-D");
                let (rows, cols) = (shape[0], shape[1]);
                let mut scales = Vec::with_capacity(rows);
                for _ in 0..rows {
                    scales.push(f16_to_f32(read_u16(body, &mut at)));
                }
                let plen = read_u32(body, &mut at) as usize;
                let payload = read_bytes(body, &mut at, plen);
                let n_trits = rows * cols * p as usize;
                assert_eq!(plen, n_trits.div_ceil(5), "payload length mismatch");
                let trits = unpack_canonical(payload, n_trits).expect("canonical 5-trit payload");
                let mut vals = Vec::with_capacity(rows * cols);
                let mut ti = 0usize;
                for &sc in scales.iter().take(rows) {
                    for _c in 0..cols {
                        let mut q = 0i64;
                        let mut pow = 1i64;
                        for _k in 0..p {
                            let d = match trits[ti] {
                                Ternary::False => -1,
                                Ternary::Unknown => 0,
                                Ternary::True => 1,
                            };
                            ti += 1;
                            q += d * pow;
                            pow *= 3;
                        }
                        assert!(q >= -maxmag && q <= maxmag);
                        vals.push(q as f32 * sc);
                    }
                }
                vals
            }
            KIND_DENSE => {
                let mut vals = Vec::with_capacity(numel);
                for _ in 0..numel {
                    vals.push(f16_to_f32(read_u16(body, &mut at)));
                }
                vals
            }
            _ => panic!("bad tensor kind {kind}"),
        };
        tensors.push(Tensor { name, shape, data });
    }
    assert_eq!(at, body.len(), "trailing bytes in NTP body");
    tensors
}

fn cmd_pack(raw: &Path, ntp: &Path, p: u32) {
    let tensors = read_raw(raw);
    let (bytes, st) = pack_ntp(&tensors, p);
    fs::write(ntp, &bytes).expect("write ntp");
    // immediately round-trip through the strict decoder
    let back = unpack_ntp(&bytes);
    assert_eq!(back.len(), tensors.len());
    let total_params: usize = tensors.iter().map(|t| t.data.len()).sum();
    let header = bytes.len() - st.trit_bytes - st.scale_bytes - st.dense_bytes;
    println!(
        "p={p} tensors={} (matrices={} dense={})",
        tensors.len(),
        st.matrices,
        st.dense
    );
    println!(
        "params={total_params} total_bytes={} (orig f32={}B, ratio={:.2}x)",
        bytes.len(),
        total_params * 4,
        (total_params * 4) as f64 / bytes.len() as f64
    );
    println!(
        "  trit_payload={}B row_scales_f16={}B dense_f16={}B header+checksum={}B",
        st.trit_bytes, st.scale_bytes, st.dense_bytes, header
    );
    println!(
        "  nonzero_digits={}/{} ({:.1}%)",
        st.nonzero_digits,
        st.total_digits,
        100.0 * st.nonzero_digits as f64 / st.total_digits as f64
    );
    // verify reconstruction matches direct quantization for the largest matrix
    let big = tensors
        .iter()
        .enumerate()
        .filter(|(_, t)| is_matrix(t))
        .max_by_key(|(_, t)| t.data.len())
        .unwrap()
        .0;
    let back_big = &back[big];
    let src = &tensors[big];
    let (rows, cols) = (src.shape[0], src.shape[1]);
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for r in 0..rows {
        let row = &src.data[r * cols..(r + 1) * cols];
        let maxabs = row.iter().fold(0.0f32, |m, &w| m.max(w.abs()));
        let scale = if maxabs > 0.0 {
            maxabs / ((3u32.pow(p) - 1) / 2) as f32
        } else {
            0.0
        };
        let scale_h = f16_to_f32(f32_to_f16(scale));
        for c in 0..cols {
            let q = if scale > 0.0 {
                ((row[c] / scale).round() as i32)
                    .clamp(-((3i32.pow(p) - 1) / 2), (3i32.pow(p) - 1) / 2)
            } else {
                0
            };
            let expect = q as f32 * scale_h;
            let got = back_big.data[r * cols + c];
            assert!(
                (expect - got).abs() < 1e-6,
                "round-trip mismatch expect={expect} got={got}"
            );
            let d = (got - row[c]) as f64;
            num += d * d;
            den += (row[c] as f64) * (row[c] as f64);
        }
    }
    println!(
        "  largest matrix {} reconstruct rel_err={:.4}",
        src.name,
        (num / den).sqrt()
    );
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  nedo-trit-pack pack <raw.f32> <out.ntp> [planes=3]\n  nedo-trit-pack unpack <in.ntp> <out_raw.f32>\n  nedo-trit-pack selftest <raw.f32> <packed.ntp>\n  nedo-trit-pack rollout <packed.ntp> [--frames N] [--res N] [--layers N] [--iterations N] [--no-dat] ..."
    );
    std::process::exit(2);
}

pub fn run_cli() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        usage();
    }
    match args[1].as_str() {
        "pack" => {
            let p = args
                .get(4)
                .map(|s| s.parse::<u32>().expect("planes"))
                .unwrap_or(3);
            cmd_pack(Path::new(&args[2]), Path::new(&args[3]), p);
        }
        "unpack" => {
            let bytes = fs::read(&args[2]).expect("read ntp");
            let tensors = unpack_ntp(&bytes);
            write_raw(Path::new(&args[3]), &tensors);
            println!("unpacked {} tensors -> {}", tensors.len(), args[3]);
        }
        "selftest" => {
            infer::cmd_selftest(Path::new(&args[2]), Path::new(&args[3]));
        }
        "rollout" => {
            rollout::cmd_rollout(&args[2], &args[3..]);
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_roundtrips_normal_and_small_values() {
        for &v in &[0.0f32, 1.0, -1.0, 0.1, -0.03, 1.5, 1e-4, 6e-5, 1e-6] {
            let h = f32_to_f16(v);
            let back = f16_to_f32(h);
            let tol = v.abs() * 0.001 + 1e-7;
            assert!((back - v).abs() <= tol, "v={v} back={back}");
        }
    }

    #[test]
    fn balanced_digits_reconstruct_all_p3_values() {
        for q in -13..=13 {
            let ds = balanced_digits(q, 3);
            let v: i32 = ds
                .iter()
                .enumerate()
                .map(|(k, d)| d * 3i32.pow(k as u32))
                .sum();
            assert_eq!(v, q);
        }
    }

    #[test]
    fn pack_unpack_small_tensor_roundtrips() {
        let tensors = vec![
            Tensor {
                name: "a.weight".into(),
                shape: vec![2, 3],
                data: vec![0.1, -0.4, 0.25, -0.05, 0.3, -0.2],
            },
            Tensor {
                name: "b.bias".into(),
                shape: vec![3],
                data: vec![0.5, -0.125, 1.0],
            },
        ];
        let (bytes, st) = pack_ntp(&tensors, 3);
        let back = unpack_ntp(&bytes);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].shape, vec![2, 3]);
        assert_eq!(back[1].data.len(), 3);
        assert!(st.trit_bytes > 0 && st.scale_bytes == 4 && st.dense_bytes == 6);
    }
}
