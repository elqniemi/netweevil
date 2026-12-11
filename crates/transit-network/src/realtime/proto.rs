//! The parts of GTFS Realtime that routing uses, read from protobuf.
//!
//! Field numbers follow `gtfs-realtime.proto` beside this file, which is
//! Copyright 2015 The GTFS Specifications Authors, Apache License 2.0.
//! Unknown fields are skipped, as the format asks for.

use anyhow::{Context, Result, bail, ensure};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FeedMessage {
    pub version: String,
    pub differential: bool,
    /// POSIX time of the data.
    pub timestamp: Option<u64>,
    pub entities: Vec<FeedEntity>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FeedEntity {
    pub id: String,
    pub is_deleted: bool,
    pub trip_update: Option<TripUpdate>,
    pub alert: Option<Alert>,
    /// Vehicle positions, shapes, stops and trip modifications are not used.
    pub other: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TripUpdate {
    pub trip: TripDescriptor,
    pub stop_times: Vec<StopTimeUpdate>,
    pub delay: Option<i32>,
    pub properties: TripProperties,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TripDescriptor {
    pub trip_id: Option<String>,
    pub route_id: Option<String>,
    pub direction_id: Option<u32>,
    pub start_time: Option<String>,
    pub start_date: Option<String>,
    pub relationship: TripRelationship,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TripRelationship {
    #[default]
    Scheduled,
    Added,
    Unscheduled,
    Canceled,
    Replacement,
    Duplicated,
    Deleted,
    New,
    Unknown(u64),
}

impl TripRelationship {
    fn from_number(value: u64) -> Self {
        match value {
            0 => Self::Scheduled,
            1 => Self::Added,
            2 => Self::Unscheduled,
            3 => Self::Canceled,
            5 => Self::Replacement,
            6 => Self::Duplicated,
            7 => Self::Deleted,
            8 => Self::New,
            other => Self::Unknown(other),
        }
    }

    fn number(self) -> u64 {
        match self {
            Self::Scheduled => 0,
            Self::Added => 1,
            Self::Unscheduled => 2,
            Self::Canceled => 3,
            Self::Replacement => 5,
            Self::Duplicated => 6,
            Self::Deleted => 7,
            Self::New => 8,
            Self::Unknown(other) => other,
        }
    }
}

/// The new trip of a duplicated one, and other changes of the trip.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TripProperties {
    pub trip_id: Option<String>,
    pub start_date: Option<String>,
    pub start_time: Option<String>,
    pub headsign: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StopTimeUpdate {
    pub stop_sequence: Option<u32>,
    pub stop_id: Option<String>,
    pub arrival: Option<StopTimeEvent>,
    pub departure: Option<StopTimeEvent>,
    pub relationship: StopRelationship,
    pub assigned_stop_id: Option<String>,
    /// `DropOffPickupType`; zero is regular.
    pub pickup_type: Option<u64>,
    pub drop_off_type: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StopRelationship {
    #[default]
    Scheduled,
    Skipped,
    NoData,
    Unscheduled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StopTimeEvent {
    pub delay: Option<i32>,
    pub time: Option<i64>,
    pub scheduled_time: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Alert {
    pub active_periods: Vec<TimeRange>,
    /// When the riders are affected; it counts more than the active periods.
    pub impact_periods: Vec<TimeRange>,
    pub informed: Vec<EntitySelector>,
    pub cause: u64,
    pub effect: u64,
    pub url: Vec<Translation>,
    pub header: Vec<Translation>,
    pub description: Vec<Translation>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimeRange {
    pub start: Option<u64>,
    pub end: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntitySelector {
    pub agency_id: Option<String>,
    pub route_id: Option<String>,
    pub route_type: Option<i32>,
    pub trip: Option<TripDescriptor>,
    pub stop_id: Option<String>,
    pub direction_id: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Translation {
    pub text: String,
    pub language: Option<String>,
}

/// One field of a message: its number and value.
enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    /// A fixed-width number; none of the fields read here has one.
    Fixed,
}

impl<'a> Value<'a> {
    fn number(&self) -> Result<u64> {
        match self {
            Self::Number(value) => Ok(*value),
            _ => bail!("a field has the wrong type"),
        }
    }

    /// Negative numbers are written as 64-bit two's complement.
    fn signed(&self) -> Result<i64> {
        Ok(self.number()? as i64)
    }

    fn small(&self) -> Result<i32> {
        i32::try_from(self.signed()?).context("a number is out of range")
    }

    fn unsigned(&self) -> Result<u32> {
        u32::try_from(self.number()?).context("a number is out of range")
    }

    fn bytes(&self) -> Result<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            _ => bail!("a field has the wrong type"),
        }
    }

    /// Producers sometimes write Latin-1; one bad byte should not cost the
    /// whole message.
    fn text(&self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
}

fn varint(bytes: &mut &[u8]) -> Result<u64> {
    let mut value = 0_u64;
    for shift in (0..70).step_by(7) {
        let (first, rest) = bytes.split_first().context("the message ends too early")?;
        *bytes = rest;
        if shift < 64 {
            value |= u64::from(first & 0x7f) << shift;
        }
        if first & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("a number is longer than ten bytes")
}

fn take<'a>(bytes: &mut &'a [u8], length: usize) -> Result<&'a [u8]> {
    ensure!(length <= bytes.len(), "the message ends too early");
    let (taken, rest) = bytes.split_at(length);
    *bytes = rest;
    Ok(taken)
}

/// Reads the fields of one message.
fn fields<'a>(
    mut bytes: &'a [u8],
    mut visit: impl FnMut(u64, Value<'a>) -> Result<()>,
) -> Result<()> {
    while !bytes.is_empty() {
        let key = varint(&mut bytes)?;
        let value = match key & 7 {
            0 => Value::Number(varint(&mut bytes)?),
            1 => {
                take(&mut bytes, 8)?;
                Value::Fixed
            }
            2 => {
                let length = usize::try_from(varint(&mut bytes)?)?;
                Value::Bytes(take(&mut bytes, length)?)
            }
            5 => {
                take(&mut bytes, 4)?;
                Value::Fixed
            }
            kind => bail!("unknown wire type {kind}"),
        };
        visit(key >> 3, value)?;
    }
    Ok(())
}

impl FeedMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut message = Self::default();
        let mut has_header = false;
        fields(bytes, |field, value| {
            match field {
                1 => {
                    has_header = true;
                    fields(value.bytes()?, |field, value| {
                        match field {
                            1 => message.version = value.text()?,
                            2 => message.differential = value.number()? == 1,
                            3 => message.timestamp = Some(value.number()?).filter(|t| *t > 0),
                            _ => {}
                        }
                        Ok(())
                    })?;
                }
                2 => message.entities.push(FeedEntity::decode(value.bytes()?)?),
                _ => {}
            }
            Ok(())
        })
        .context("not a GTFS Realtime message")?;
        ensure!(has_header, "not a GTFS Realtime message: it has no header");
        Ok(message)
    }
}

impl FeedEntity {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut entity = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => entity.id = value.text()?,
                2 => entity.is_deleted = value.number()? != 0,
                3 => entity.trip_update = Some(TripUpdate::decode(value.bytes()?)?),
                5 => entity.alert = Some(Alert::decode(value.bytes()?)?),
                _ => entity.other = true,
            }
            Ok(())
        })?;
        Ok(entity)
    }
}

impl TripUpdate {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut update = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => update.trip = TripDescriptor::decode(value.bytes()?)?,
                2 => update
                    .stop_times
                    .push(StopTimeUpdate::decode(value.bytes()?)?),
                5 => update.delay = Some(value.small()?),
                6 => {
                    let properties = &mut update.properties;
                    fields(value.bytes()?, |field, value| {
                        match field {
                            1 => properties.trip_id = Some(value.text()?),
                            2 => properties.start_date = Some(value.text()?),
                            3 => properties.start_time = Some(value.text()?),
                            5 => properties.headsign = Some(value.text()?),
                            _ => {}
                        }
                        Ok(())
                    })?;
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(update)
    }
}

impl TripDescriptor {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut trip = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => trip.trip_id = Some(value.text()?).filter(|id| !id.is_empty()),
                2 => trip.start_time = Some(value.text()?).filter(|time| !time.is_empty()),
                3 => trip.start_date = Some(value.text()?).filter(|date| !date.is_empty()),
                4 => trip.relationship = TripRelationship::from_number(value.number()?),
                5 => trip.route_id = Some(value.text()?).filter(|id| !id.is_empty()),
                6 => trip.direction_id = Some(value.unsigned()?),
                _ => {}
            }
            Ok(())
        })?;
        Ok(trip)
    }
}

impl StopTimeUpdate {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut update = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => update.stop_sequence = Some(value.unsigned()?),
                2 => update.arrival = Some(StopTimeEvent::decode(value.bytes()?)?),
                3 => update.departure = Some(StopTimeEvent::decode(value.bytes()?)?),
                4 => update.stop_id = Some(value.text()?).filter(|id| !id.is_empty()),
                5 => {
                    update.relationship = match value.number()? {
                        1 => StopRelationship::Skipped,
                        2 => StopRelationship::NoData,
                        3 => StopRelationship::Unscheduled,
                        _ => StopRelationship::Scheduled,
                    }
                }
                6 => fields(value.bytes()?, |field, value| {
                    match field {
                        1 => {
                            update.assigned_stop_id =
                                Some(value.text()?).filter(|id| !id.is_empty());
                        }
                        3 => update.pickup_type = Some(value.number()?),
                        4 => update.drop_off_type = Some(value.number()?),
                        _ => {}
                    }
                    Ok(())
                })?,
                _ => {}
            }
            Ok(())
        })?;
        Ok(update)
    }
}

impl StopTimeEvent {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut event = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => event.delay = Some(value.small()?),
                // Some producers write zero for "no time".
                2 => event.time = Some(value.signed()?).filter(|time| *time > 0),
                4 => event.scheduled_time = Some(value.signed()?).filter(|time| *time > 0),
                _ => {}
            }
            Ok(())
        })?;
        Ok(event)
    }
}

impl Alert {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut alert = Self {
            cause: 1,
            effect: 8,
            ..Self::default()
        };
        fields(bytes, |field, value| {
            match field {
                1 => alert
                    .active_periods
                    .push(TimeRange::decode(value.bytes()?)?),
                3 => alert
                    .impact_periods
                    .push(TimeRange::decode(value.bytes()?)?),
                5 => alert.informed.push(EntitySelector::decode(value.bytes()?)?),
                6 => alert.cause = value.number()?,
                7 => alert.effect = value.number()?,
                8 => alert.url = translations(value.bytes()?)?,
                10 => alert.header = translations(value.bytes()?)?,
                11 => alert.description = translations(value.bytes()?)?,
                _ => {}
            }
            Ok(())
        })?;
        Ok(alert)
    }
}

impl TimeRange {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut range = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => range.start = Some(value.number()?).filter(|time| *time > 0),
                2 => range.end = Some(value.number()?).filter(|time| *time > 0),
                _ => {}
            }
            Ok(())
        })?;
        Ok(range)
    }
}

impl EntitySelector {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut selector = Self::default();
        fields(bytes, |field, value| {
            match field {
                1 => selector.agency_id = Some(value.text()?).filter(|id| !id.is_empty()),
                2 => selector.route_id = Some(value.text()?).filter(|id| !id.is_empty()),
                3 => selector.route_type = Some(value.small()?),
                4 => selector.trip = Some(TripDescriptor::decode(value.bytes()?)?),
                5 => selector.stop_id = Some(value.text()?).filter(|id| !id.is_empty()),
                6 => selector.direction_id = Some(value.unsigned()?),
                _ => {}
            }
            Ok(())
        })?;
        Ok(selector)
    }
}

fn translations(bytes: &[u8]) -> Result<Vec<Translation>> {
    let mut all = Vec::new();
    fields(bytes, |field, value| {
        if field == 1 {
            let mut one = Translation::default();
            fields(value.bytes()?, |field, value| {
                match field {
                    1 => one.text = value.text()?,
                    2 => one.language = Some(value.text()?).filter(|code| !code.is_empty()),
                    _ => {}
                }
                Ok(())
            })?;
            all.push(one);
        }
        Ok(())
    })?;
    Ok(all)
}

/// Writes messages for tests and for replaying recorded data.
#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push(value as u8 | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    fn number(&mut self, field: u64, value: Option<u64>) {
        if let Some(value) = value {
            self.varint(field << 3);
            self.varint(value);
        }
    }

    fn signed(&mut self, field: u64, value: Option<i64>) {
        self.number(field, value.map(|value| value as u64));
    }

    fn bytes(&mut self, field: u64, bytes: &[u8]) {
        self.varint(field << 3 | 2);
        self.varint(bytes.len() as u64);
        self.0.extend_from_slice(bytes);
    }

    fn text(&mut self, field: u64, text: Option<&String>) {
        if let Some(text) = text {
            self.bytes(field, text.as_bytes());
        }
    }

    fn message(&mut self, field: u64, write: impl FnOnce(&mut Writer)) {
        let mut inner = Writer::default();
        write(&mut inner);
        self.bytes(field, &inner.0);
    }

    fn trip(&mut self, field: u64, trip: &TripDescriptor) {
        self.message(field, |out| {
            out.text(1, trip.trip_id.as_ref());
            out.text(2, trip.start_time.as_ref());
            out.text(3, trip.start_date.as_ref());
            out.number(4, Some(trip.relationship.number()));
            out.text(5, trip.route_id.as_ref());
            out.number(6, trip.direction_id.map(u64::from));
        });
    }

    fn event(&mut self, field: u64, event: Option<StopTimeEvent>) {
        if let Some(event) = event {
            self.message(field, |out| {
                out.signed(1, event.delay.map(i64::from));
                out.signed(2, event.time);
                out.signed(4, event.scheduled_time);
            });
        }
    }

    fn translations(&mut self, field: u64, texts: &[Translation]) {
        if !texts.is_empty() {
            self.message(field, |out| {
                for text in texts {
                    out.message(1, |out| {
                        out.text(1, Some(&text.text));
                        out.text(2, text.language.as_ref());
                    });
                }
            });
        }
    }
}

impl FeedMessage {
    /// The message as bytes that [`Self::decode`] reads.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        out.message(1, |out| {
            out.text(1, Some(&self.version));
            out.number(2, Some(u64::from(self.differential)));
            out.number(3, self.timestamp);
        });
        for entity in &self.entities {
            out.message(2, |out| {
                out.text(1, Some(&entity.id));
                out.number(2, Some(u64::from(entity.is_deleted)));
                if let Some(update) = &entity.trip_update {
                    out.message(3, |out| write_trip_update(out, update));
                }
                if let Some(alert) = &entity.alert {
                    out.message(5, |out| write_alert(out, alert));
                }
            });
        }
        out.0
    }
}

fn write_trip_update(out: &mut Writer, update: &TripUpdate) {
    out.trip(1, &update.trip);
    for stop in &update.stop_times {
        out.message(2, |out| {
            out.number(1, stop.stop_sequence.map(u64::from));
            out.event(2, stop.arrival);
            out.event(3, stop.departure);
            out.text(4, stop.stop_id.as_ref());
            out.number(5, Some(stop.relationship as u64));
            if stop.assigned_stop_id.is_some()
                || stop.pickup_type.is_some()
                || stop.drop_off_type.is_some()
            {
                out.message(6, |out| {
                    out.text(1, stop.assigned_stop_id.as_ref());
                    out.number(3, stop.pickup_type);
                    out.number(4, stop.drop_off_type);
                });
            }
        });
    }
    out.signed(5, update.delay.map(i64::from));
    if update.properties != TripProperties::default() {
        out.message(6, |out| {
            out.text(1, update.properties.trip_id.as_ref());
            out.text(2, update.properties.start_date.as_ref());
            out.text(3, update.properties.start_time.as_ref());
            out.text(5, update.properties.headsign.as_ref());
        });
    }
}

fn write_alert(out: &mut Writer, alert: &Alert) {
    for (field, ranges) in [(1, &alert.active_periods), (3, &alert.impact_periods)] {
        for range in ranges {
            out.message(field, |out| {
                out.number(1, range.start);
                out.number(2, range.end);
            });
        }
    }
    for selector in &alert.informed {
        out.message(5, |out| {
            out.text(1, selector.agency_id.as_ref());
            out.text(2, selector.route_id.as_ref());
            out.signed(3, selector.route_type.map(i64::from));
            if let Some(trip) = &selector.trip {
                out.trip(4, trip);
            }
            out.text(5, selector.stop_id.as_ref());
            out.number(6, selector.direction_id.map(u64::from));
        });
    }
    out.number(6, Some(alert.cause));
    out.number(7, Some(alert.effect));
    out.translations(8, &alert.url);
    out.translations(10, &alert.header);
    out.translations(11, &alert.description);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let message = FeedMessage {
            version: "2.0".into(),
            differential: true,
            timestamp: Some(1_700_000_000),
            entities: vec![
                FeedEntity {
                    id: "one".into(),
                    trip_update: Some(TripUpdate {
                        trip: TripDescriptor {
                            trip_id: Some("t".into()),
                            start_date: Some("20261214".into()),
                            relationship: TripRelationship::Duplicated,
                            direction_id: Some(1),
                            ..Default::default()
                        },
                        stop_times: vec![StopTimeUpdate {
                            stop_sequence: Some(300),
                            arrival: Some(StopTimeEvent {
                                delay: Some(-90),
                                time: None,
                                scheduled_time: Some(1_700_000_500),
                            }),
                            relationship: StopRelationship::NoData,
                            assigned_stop_id: Some("b".into()),
                            ..Default::default()
                        }],
                        delay: Some(-5),
                        properties: TripProperties {
                            trip_id: Some("t2".into()),
                            ..Default::default()
                        },
                    }),
                    ..Default::default()
                },
                FeedEntity {
                    id: "two".into(),
                    is_deleted: true,
                    alert: Some(Alert {
                        active_periods: vec![TimeRange {
                            start: Some(5),
                            end: None,
                        }],
                        informed: vec![EntitySelector {
                            route_type: Some(3),
                            stop_id: Some("s".into()),
                            ..Default::default()
                        }],
                        cause: 4,
                        effect: 1,
                        header: vec![Translation {
                            text: "Staking".into(),
                            language: Some("nl".into()),
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
        };
        let bytes = message.encode();
        assert_eq!(FeedMessage::decode(&bytes).unwrap(), message);
        // A message that was cut off is refused at every length but one that
        // ends between two entities.
        let whole = (1..bytes.len())
            .filter(|length| FeedMessage::decode(&bytes[..*length]).is_ok())
            .count();
        assert_eq!(whole, 2);
        assert!(FeedMessage::decode(b"<html>not found</html>").is_err());
        assert!(FeedMessage::decode(b"").is_err());
    }

    #[test]
    fn fields_of_newer_versions_are_skipped() {
        let mut bytes = FeedMessage {
            version: "2.0".into(),
            ..Default::default()
        }
        .encode();
        // Extension 1001 as a fixed 64-bit number, and field 99 as bytes.
        let mut out = Writer::default();
        out.varint(1001 << 3 | 1);
        out.0.extend_from_slice(&[7; 8]);
        out.bytes(99, b"later");
        bytes.extend(out.0);
        assert_eq!(FeedMessage::decode(&bytes).unwrap().version, "2.0");
    }
}
