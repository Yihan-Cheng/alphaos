//! Integer operations admitted by the read-only loop interpreter.
//! All offsets are relative to the instruction, including compressed jumps.
use Op::*;
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Op {
    Add,
    Sub,
    And,
    Or,
    Xor,
    AndNot,
    AddI,
    XorI,
    AndI,
    OrI,
    Shl,
    Shr,
    Load,
    Equal,
    NotEqual,
    Below,
    AboveEq,
    Jump,
    Mov,
}
#[derive(Clone, Copy)]
pub(super) struct Ins {
    pub op: Op,
    pub d: usize,
    pub a: usize,
    pub b: usize,
    pub imm: usize,
    pub bytes: usize,
}

fn sx(n: usize, bits: u32) -> usize {
    (((n << (64 - bits)) as isize) >> (64 - bits)) as usize
}

#[cfg(target_arch = "riscv64")]
pub(super) fn parse(i: usize) -> Option<Ins> {
    if i & 3 != 3 {
        return compressed(i & 65535);
    }
    let mut d = i >> 7 & 31;
    let mut a = i >> 15 & 31;
    let mut b = i >> 20 & 31;
    let f = i >> 12 & 7;
    let mut imm = sx(i >> 20, 12);
    let op = match i & 127 {
        3 if f == 3 => Load,
        0x13 => match f {
            0 => AddI,
            4 => XorI,
            7 => AndI,
            6 => OrI,
            1 if i >> 26 == 0 => Shl,
            5 if i >> 26 == 0 => Shr,
            _ => return None,
        },
        0x33 => match (i >> 25, f) {
            (0, 0) => Add,
            (32, 0) => Sub,
            (0, 4) => Xor,
            (0, 7) => And,
            (0, 6) => Or,
            _ => return None,
        },
        0x63 => {
            imm = sx(
                (i >> 31 << 12)
                    | ((i >> 7 & 1) << 11)
                    | ((i >> 25 & 63) << 5)
                    | ((i >> 8 & 15) << 1),
                13,
            );
            d = 0;
            match f {
                0 => Equal,
                1 => NotEqual,
                6 => Below,
                7 => AboveEq,
                _ => return None,
            }
        }
        0x6f if d == 0 => {
            a = 0;
            b = 0;
            imm = sx(
                (i >> 31 << 20) | (i & 0xff000) | ((i >> 20 & 1) << 11) | ((i >> 21 & 1023) << 1),
                21,
            );
            Jump
        }
        _ => return None,
    };
    Some(Ins {
        op,
        d,
        a,
        b,
        imm,
        bytes: 4,
    })
}

#[cfg(target_arch = "riscv64")]
fn compressed(i: usize) -> Option<Ins> {
    let rd = i >> 7 & 31;
    let rs = i >> 2 & 31;
    let p = 8 + (rd & 7);
    let q = 8 + (rs & 7);
    let v = ((i >> 12 & 1) << 5) | rs;
    let (op, d, a, b, imm) = match (i & 3, i >> 13) {
        (0, 3) => (Load, q, p, 0, ((i >> 10 & 7) << 3) | ((i >> 5 & 3) << 6)),
        (1, 0) => (AddI, rd, rd, 0, sx(v, 6)),
        (1, 2) => (AddI, rd, 0, 0, sx(v, 6)),
        (1, 4) => match i >> 10 & 3 {
            0 => (Shr, p, p, 0, v),
            2 => (AndI, p, p, 0, sx(v, 6)),
            3 if i >> 12 & 1 == 0 => ([Sub, Xor, Or, And][i >> 5 & 3], p, p, q, 0),
            _ => return None,
        },
        (1, 5) => (
            Jump,
            0,
            0,
            0,
            sx(
                ((i >> 12 & 1) << 11)
                    | ((i >> 11 & 1) << 4)
                    | ((i >> 9 & 3) << 8)
                    | ((i >> 8 & 1) << 10)
                    | ((i >> 7 & 1) << 6)
                    | ((i >> 6 & 1) << 7)
                    | ((i >> 3 & 7) << 1)
                    | ((i >> 2 & 1) << 5),
                12,
            ),
        ),
        (1, 6 | 7) => (
            if i >> 13 == 6 { Equal } else { NotEqual },
            0,
            p,
            0,
            sx(
                ((i >> 12 & 1) << 8)
                    | ((i >> 10 & 3) << 3)
                    | ((i >> 5 & 3) << 6)
                    | ((i >> 3 & 3) << 1)
                    | ((i >> 2 & 1) << 5),
                9,
            ),
        ),
        (2, 0) if rd != 0 => (Shl, rd, rd, 0, v),
        (2, 4) if rd != 0 && rs != 0 => {
            if i >> 12 & 1 == 1 {
                (Add, rd, rd, rs, 0)
            } else {
                (Mov, rd, rs, 0, 0)
            }
        }
        _ => return None,
    };
    Some(Ins {
        op,
        d,
        a,
        b,
        imm,
        bytes: 2,
    })
}

#[cfg(target_arch = "loongarch64")]
pub(super) fn parse(i: usize) -> Option<Ins> {
    let mut d = i & 31;
    let a = i >> 5 & 31;
    let mut b = i >> 10 & 31;
    let mut imm = sx(i >> 10 & 4095, 12);
    let op = match i >> 26 {
        0x09 if i >> 24 == 0x26 => {
            imm = sx((i >> 10) & 16383, 14) << 2;
            Load
        }
        0x10 | 0x11 => {
            imm = sx(((i & 31) << 16) | (i >> 10 & 65535), 21) << 2;
            d = 0;
            b = 0;
            if i >> 26 == 0x10 {
                Equal
            } else {
                NotEqual
            }
        }
        0x14 => {
            imm = sx(((i & 1023) << 16) | (i >> 10 & 65535), 26) << 2;
            d = 0;
            Jump
        }
        0x16 | 0x17 | 0x1a | 0x1b => {
            imm = sx(i >> 10 & 65535, 16) << 2;
            b = d;
            d = 0;
            match i >> 26 {
                0x16 => Equal,
                0x17 => NotEqual,
                0x1a => Below,
                _ => AboveEq,
            }
        }
        _ => match i >> 22 {
            0xa3 => Load,
            0xb => AddI,
            0xd | 0xe | 0xf => {
                imm &= 4095;
                [AndI, OrI, XorI][(i >> 22) - 13]
            }
            _ => match i >> 15 {
                0x21 => Add,
                0x23 => Sub,
                0x29 => And,
                0x2a => Or,
                0x2b => Xor,
                0x2d => AndNot,
                _ => return None,
            },
        },
    };
    Some(Ins {
        op,
        d,
        a,
        b,
        imm,
        bytes: 4,
    })
}
