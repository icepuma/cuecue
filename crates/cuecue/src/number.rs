//! Numeric conversions from Go CUE's cue/types.go.
use crate::{Context, Error, Int, Kind, Literal, Num, Value};
use cuecue_num::Decimal;
use std::cmp::Ordering::{self, Equal, Greater, Less};
use std::sync::LazyLock;

fn checked<T>((value, direction): (T, Ordering)) -> Result<T, Error> {
    match direction {
        Equal => Ok(value),
        Greater => Err(Error::msg("value was rounded up")),
        Less => Err(Error::msg("value was rounded down")),
    }
}

impl Context {
    fn number(&mut self, v: Value, want: Kind) -> Result<Num, Error> {
        let v = self.check_kind(v, want).map_err(|e| self.task_error(&e))?;
        match self.literal(v) {
            Some(Literal::Num(n)) => Ok(n),
            _ => Err(Error::msg("not a number")),
        }
    }

    /// The signed decimal coefficient and exponent, without normalization.
    pub fn mant_exp(&mut self, v: Value) -> Result<(Int, i32), Error> {
        self.number(v, Kind::NUMBER)?
            .mant_exp()
            .ok_or_else(|| Error::msg("infinite"))
    }

    /// The arbitrary-precision integer in a CUE int.
    pub fn int(&mut self, v: Value) -> Result<Int, Error> {
        self.number(v, Kind::INT)?
            .to_int()
            .ok_or_else(|| Error::msg("infinite"))
    }

    /// Append the integer in base 2 through 62.
    pub fn append_int(&mut self, v: Value, out: &mut Vec<u8>, base: u32) -> Result<(), Error> {
        self.int(v)?
            .append_radix(out, base)
            .map_err(|e| Error::msg(e.to_string()))
    }

    /// Append a number with CUE's e, E, f, g or G format.
    pub fn append_float(
        &mut self,
        v: Value,
        out: &mut Vec<u8>,
        format: u8,
        precision: i64,
    ) -> Result<(), Error> {
        self.number(v, Kind::NUMBER)?
            .append_float(out, format, precision)
            .map_err(|e| Error::msg(e.to_string()))
    }

    /// The signed integer, or an error if outside the i64 range.
    pub fn int64(&mut self, v: Value) -> Result<i64, Error> {
        checked(self.int64_with_range(v)?)
    }

    /// Go's saturated result and its ordering relative to the input.
    pub fn int64_with_range(&mut self, v: Value) -> Result<(i64, Ordering), Error> {
        let n = self.int(v)?;
        Ok(match n.to_i64() {
            Some(i) => (i, Equal),
            None if n.is_negative() => (i64::MIN, Greater),
            None => (i64::MAX, Less),
        })
    }

    /// The unsigned integer, or an error if outside the u64 range.
    pub fn uint64(&mut self, v: Value) -> Result<u64, Error> {
        checked(self.uint64_with_range(v)?)
    }

    /// Go's saturated result and its ordering relative to the input.
    pub fn uint64_with_range(&mut self, v: Value) -> Result<(u64, Ordering), Error> {
        let n = self.int(v)?;
        Ok(match n.to_u64() {
            Some(i) => (i, Equal),
            None if n.is_negative() => (0, Greater),
            None => (u64::MAX, Less),
        })
    }

    /// The nearest f64, or an error for underflow or overflow.
    pub fn float64(&mut self, v: Value) -> Result<f64, Error> {
        checked(self.float64_with_range(v)?)
    }

    /// Go's result and range status. Equal means in range, even if the nearest
    /// binary float cannot represent the exact decimal.
    pub fn float64_with_range(&mut self, v: Value) -> Result<(f64, Ordering), Error> {
        // CUE compares the decimal to these 40-digit bounds before rounding to binary.
        static MIN: LazyLock<Decimal> = LazyLock::new(|| {
            "4.940656458412465441765687928682213723651e-324"
                .parse()
                .expect("minimum f64")
        });
        static MAX: LazyLock<Decimal> = LazyLock::new(|| {
            "1.797693134862315708145274237317043567981e+308"
                .parse()
                .expect("maximum f64")
        });
        let n = self.number(v, Kind::NUMBER)?;
        let d = n.value();
        if d.is_zero() {
            return Ok((0.0, Equal));
        }
        let abs = d.abs();
        if abs.compare(&MIN) == Less {
            return Ok(if d.is_negative() {
                (-0.0, Greater)
            } else {
                (0.0, Less)
            });
        }
        if abs.compare(&MAX) == Greater {
            return Ok(if d.is_negative() {
                (f64::NEG_INFINITY, Less)
            } else {
                (f64::INFINITY, Greater)
            });
        }
        d.to_f64()
            .map(|f| (f, Equal))
            .ok_or_else(|| Error::msg("invalid float"))
    }
}
