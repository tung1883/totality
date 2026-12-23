//! Arithmetic in GF(2^8) as RAID 6 uses it: the field of 256 elements made with the polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D) and the
//! generator 2. The second parity block of a RAID 6 stripe is `Q = sum over the data blocks of g^i * D_i` with `g = 2`.

pub struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf {
    pub fn new() -> Gf {
        let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
        let mut x = 1u16;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11D;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf { exp, log }
    }

    pub fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }

    /// `g^n`
    pub fn pow2(&self, n: usize) -> u8 {
        self.exp[n % 255]
    }

    /// The inverse of a nonzero element.
    pub fn inv(&self, a: u8) -> u8 {
        assert!(a != 0, "zero has no inverse");
        self.exp[255 - self.log[a as usize] as usize]
    }

    pub fn div(&self, a: u8, b: u8) -> u8 {
        self.mul(a, self.inv(b))
    }

    /// `dst[i] ^= c * src[i]` for the whole slice.
    pub fn mul_add(&self, dst: &mut [u8], src: &[u8], c: u8) {
        if c == 0 {
            return;
        }
        let lc = self.log[c as usize] as usize;
        for (d, &s) in dst.iter_mut().zip(src) {
            if s != 0 {
                *d ^= self.exp[self.log[s as usize] as usize + lc];
            }
        }
    }

    /// `dst[i] = c * dst[i]`
    pub fn scale(&self, dst: &mut [u8], c: u8) {
        for d in dst.iter_mut() {
            *d = self.mul(*d, c);
        }
    }
}

impl Default for Gf {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values_of_the_field() {
        let g = Gf::new();
        // 2^7 = 0x80, and the first reduction: 2^8 = 0x1D
        assert_eq!(g.pow2(7), 0x80);
        assert_eq!(g.pow2(8), 0x1D);
        assert_eq!(g.pow2(9), 0x3A);
        // 0x80 * 2 wraps around through the polynomial
        assert_eq!(g.mul(0x80, 2), 0x1D);
        assert_eq!(g.mul(2, 2), 4);
        // the order of the generator is 255: g^255 = 1 and no smaller power is
        assert_eq!(g.pow2(255), 1);
        assert!((1..255).all(|n| g.pow2(n) != 1));
        // all 255 nonzero elements appear exactly once as g^0..g^254
        let mut seen = [false; 256];
        for n in 0..255 {
            assert!(!std::mem::replace(&mut seen[g.pow2(n) as usize], true));
        }
        assert!(!seen[0]);
    }

    #[test]
    fn every_nonzero_element_has_an_inverse() {
        let g = Gf::new();
        for a in 1..=255u8 {
            assert_eq!(g.mul(a, g.inv(a)), 1, "{a}");
            assert_eq!(g.div(a, a), 1);
        }
    }

    #[test]
    fn multiplication_is_a_field() {
        let g = Gf::new();
        for a in (0..=255u8).step_by(7) {
            assert_eq!(g.mul(a, 0), 0);
            assert_eq!(g.mul(a, 1), a);
            for b in (0..=255u8).step_by(11) {
                assert_eq!(g.mul(a, b), g.mul(b, a));
                for c in (0..=255u8).step_by(37) {
                    assert_eq!(g.mul(a, b ^ c), g.mul(a, b) ^ g.mul(a, c), "distributes");
                    assert_eq!(g.mul(g.mul(a, b), c), g.mul(a, g.mul(b, c)), "associates");
                }
            }
        }
    }

    #[test]
    fn mul_add_and_scale_agree_with_mul() {
        let g = Gf::new();
        let src: Vec<u8> = (0..=255).collect();
        let mut dst = vec![0x55u8; 256];
        g.mul_add(&mut dst, &src, 0x1D);
        assert!(dst.iter().zip(&src).all(|(&d, &s)| d == 0x55 ^ g.mul(s, 0x1D)));
        let mut s2 = src.clone();
        g.scale(&mut s2, 0x8E);
        assert!(s2.iter().zip(&src).all(|(&a, &b)| a == g.mul(b, 0x8E)));
    }
}
