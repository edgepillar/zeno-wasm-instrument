//! Unsigned 256-bit integers as they stand on the wire: 32 bytes, big-endian.
//! Two of them compare like the arrays they are.

pub type U256 = [u8; 32];

pub const ZERO: U256 = [0; 32];

/// `None` above 2^256 - 1.
pub(crate) fn add(a: &U256, b: &U256) -> Option<U256> {
    let mut sum = ZERO;
    let mut carry = 0;
    for at in (0..32).rev() {
        let digit = u16::from(a[at]) + u16::from(b[at]) + carry;
        sum[at] = digit as u8;
        carry = digit >> 8;
    }
    (carry == 0).then_some(sum)
}

/// `None` below 0.
pub(crate) fn sub(a: &U256, b: &U256) -> Option<U256> {
    let mut difference = ZERO;
    let mut borrow = 0;
    for at in (0..32).rev() {
        let digit = i16::from(a[at]) - i16::from(b[at]) - borrow;
        difference[at] = digit as u8;
        borrow = i16::from(digit < 0);
    }
    (borrow == 0).then_some(difference)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(value: u128) -> U256 {
        let mut number = ZERO;
        number[16..].copy_from_slice(&value.to_be_bytes());
        number
    }

    #[test]
    fn carries_and_borrows_cross_every_byte() {
        let max = [0xFF; 32];
        assert_eq!(add(&max, &number(1)), None);
        assert_eq!(add(&max, &ZERO), Some(max));
        assert_eq!(sub(&ZERO, &number(1)), None);
        assert_eq!(sub(&max, &max), Some(ZERO));
        let above = add(&number(u128::MAX), &number(1)).unwrap();
        assert_eq!(above[15], 1);
        assert_eq!(sub(&above, &number(1)), Some(number(u128::MAX)));
        for (a, b) in [
            (0xFFFF, 1),
            (0x1_0000, 0xFF),
            (u128::MAX / 3, u128::MAX / 5),
        ] {
            assert_eq!(add(&number(a), &number(b)), Some(number(a + b)));
            assert_eq!(sub(&number(a), &number(b)), Some(number(a - b)));
            assert_eq!(sub(&number(b), &number(a)), None);
        }
    }
}
