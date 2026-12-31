/// A calendar date as days since 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date(pub i64);

impl Date {
    pub fn parse(text: &str) -> Option<Date> {
        if text.len() != 8 {
            return None;
        }
        let n: i64 = text.parse().ok()?;
        Some(Date::from_ymd(n / 10_000, n / 100 % 100, n % 100))
    }

    pub fn from_ymd(year: i64, month: i64, day: i64) -> Date {
        let y = if month <= 2 { year - 1 } else { year };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = (month + 9) % 12;
        let doy = (153 * mp + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Date(era * 146_097 + doe - 719_468)
    }

    pub fn plus(self, days: i64) -> Date {
        Date(self.0 + days)
    }

    /// 0 is Monday.
    pub fn weekday(self) -> usize {
        (self.0 + 3).rem_euclid(7) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays() {
        assert_eq!(Date::parse("19700101").unwrap().0, 0);
        assert_eq!(Date::parse("20270112").unwrap().weekday(), 1);
        assert_eq!(Date::parse("20270117").unwrap().weekday(), 6);
    }
}
