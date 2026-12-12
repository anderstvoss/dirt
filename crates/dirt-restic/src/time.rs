use dirt_core::manifest::Timestamp;

pub(crate) const MAX_BACKUP_SECONDS: i64 = 7 * 24 * 60 * 60;

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn start(year: i64) -> i64 {
    let previous = year - 1;
    365 * year + previous.div_euclid(4) - previous.div_euclid(100) + previous.div_euclid(400)
}

fn months(year: i64) -> [i64; 12] {
    [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}

fn decimal(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

pub(crate) fn parse(value: &str) -> Option<Timestamp> {
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let [y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = *date.as_bytes() else {
        return None;
    };
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let [h0, h1, b':', i0, i1, b':', s0, s1] = *clock.as_bytes() else {
        return None;
    };
    let year = decimal(&[y0, y1, y2, y3])?;
    let month = usize::try_from(decimal(&[m0, m1])?).ok()?.checked_sub(1)?;
    let day = decimal(&[d0, d1])?;
    let hour = decimal(&[h0, h1])?;
    let min = decimal(&[i0, i1])?;
    let sec = decimal(&[s0, s1])?;
    let months = months(year);
    if !(1..=*months.get(month)?).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let nanoseconds = if fraction.is_empty() {
        if clock != time {
            return None;
        }
        0
    } else {
        let exponent = 9_u32.checked_sub(u32::try_from(fraction.len()).ok()?)?;
        u32::try_from(decimal(fraction.as_bytes())?).ok()? * 10_u32.pow(exponent)
    };
    let days = start(year) - start(1970) + months[..month].iter().sum::<i64>() + day - 1;
    Some(Timestamp {
        seconds: days * 86_400 + hour * 3600 + min * 60 + sec,
        nanoseconds,
    })
}

pub(crate) fn format(time: Timestamp) -> Option<String> {
    let day = time.seconds.div_euclid(86_400) + start(1970);
    if day < start(0) || day >= start(10_000) || time.nanoseconds >= 1_000_000_000 {
        return None;
    }
    let mut low = 0;
    let mut high = 10_000;
    while high - low > 1 {
        let mid = i64::midpoint(low, high);
        if start(mid) > day {
            high = mid;
        } else {
            low = mid;
        }
    }
    let mut day = day - start(low);
    let mut month = 1;
    for length in months(low) {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    let seconds = time.seconds.rem_euclid(86_400);
    Some(format!(
        "{low:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        day + 1,
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        time.nanoseconds
    ))
}

pub(crate) fn ordered(time: Timestamp) -> (i64, u32) {
    (time.seconds, time.nanoseconds)
}
