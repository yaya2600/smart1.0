mod construction;
mod metadata;
mod sleep;

pub(super) fn encode_working_hours(
    start_hour: u32,
    start_minute: u32,
    end_hour: u32,
    end_minute: u32,
) -> i32 {
    ((1_u32 << 22)
        | ((start_hour & 0b01_1111) << 17)
        | ((start_minute & 0b11_1111) << 11)
        | ((end_hour & 0b01_1111) << 6)
        | (end_minute & 0b11_1111)) as i32
}

pub(super) fn local_time(hour: u8, minute: u8) -> time::OffsetDateTime {
    time::PrimitiveDateTime::new(
        time::Date::from_calendar_date(2026, time::Month::March, 23).unwrap_or(time::Date::MIN),
        time::Time::from_hms(hour, minute, 0).unwrap_or(time::Time::MIDNIGHT),
    )
    .assume_utc()
}
