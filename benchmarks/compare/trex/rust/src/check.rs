/// The order-sensitive fold of SPEC section 8.
#[derive(Clone, Copy, Default)]
pub struct Check(u64);

impl Check {
    const MODULUS: i64 = 1_000_000_007;

    pub fn add(&mut self, v: i64) {
        let v = v.rem_euclid(Self::MODULUS) as u64;
        self.0 = (self.0 * 31 + v) % Self::MODULUS as u64;
    }

    pub fn value(self) -> u64 {
        self.0
    }
}
