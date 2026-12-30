//! How long ago something was, as roughly as people say it.

use crate::walker::DAY;

/// The newest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Age {
    Today,
    Yesterday,
    Days(i64),
    LastWeek,
    Weeks(i64),
    Months(i64),
    Years(i64),
}

impl Age {
    /// Both in seconds since 1970.
    pub fn of(time: i64, now: i64) -> Self {
        match (now - time) / DAY {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            days @ 2..=6 => Self::Days(days),
            7..=13 => Self::LastWeek,
            days @ 14..=59 => Self::Weeks(days / 7),
            days @ 60..=729 => Self::Months(days / 30),
            days => Self::Years(days / 365),
        }
    }
}
