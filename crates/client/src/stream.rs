//! Client of the binary route stream (`GET /v1/stream/routes`).

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

use anyhow::Context;
use netweevil_columnar::frames::{
    REQUEST_FRAME_LEN, RESPONSE_HEADER_LEN, ROUTE_STREAM_PROTOCOL, RouteRequestFrame,
    RouteResponseFrame, STATUS_ERROR,
};
use netweevil_query::{BarebonesGeometry, EngineMode};

use crate::{ClientError, engine_mode_name, query_value};

/// Session options of a route stream.
#[derive(Debug, Clone)]
pub struct RouteStreamOptions {
    pub profile_id: Option<String>,
    pub engine_mode: EngineMode,
    pub snap_max_distance_m: Option<f64>,
    pub geometry: BarebonesGeometry,
    /// Requests the server reads ahead of their written answers; also the
    /// most requests [`RouteStream::route_many`] keeps outstanding.
    pub max_in_flight: usize,
}

impl Default for RouteStreamOptions {
    fn default() -> Self {
        Self {
            profile_id: None,
            engine_mode: EngineMode::Auto,
            snap_max_distance_m: None,
            geometry: BarebonesGeometry::None,
            max_in_flight: 128,
        }
    }
}

/// One upgraded connection. Requests may be pipelined with [`Self::send`]
/// and [`Self::recv`]; answers arrive in any order and carry the request
/// id.
pub struct RouteStream {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    window: usize,
    scratch: Vec<u8>,
}

impl RouteStream {
    /// Connects to `base` (`http://host:port`) and upgrades the connection.
    pub fn connect(base: &str, options: &RouteStreamOptions) -> Result<Self, ClientError> {
        let authority = base
            .strip_prefix("http://")
            .context("the route stream needs a plain http:// server URL")?
            .trim_end_matches('/');
        let address = if authority.contains(':') {
            authority.to_string()
        } else {
            format!("{authority}:80")
        };
        let stream =
            TcpStream::connect(&address).with_context(|| format!("connecting to {address}"))?;
        stream.set_nodelay(true).context("setting TCP_NODELAY")?;

        let mut path = format!(
            "/v1/stream/routes?engine_mode={}&max_in_flight={}",
            engine_mode_name(options.engine_mode)?,
            options.max_in_flight.max(1),
        );
        if let Some(profile_id) = &options.profile_id {
            let _ = write!(path, "&profile_id={}", query_value(profile_id));
        }
        if let Some(snap) = options.snap_max_distance_m {
            let _ = write!(path, "&snap_max_distance_m={snap}");
        }
        match options.geometry {
            BarebonesGeometry::None => {}
            BarebonesGeometry::Polyline5 => path.push_str("&geometry=polyline5"),
            BarebonesGeometry::Polyline6 => path.push_str("&geometry=polyline6"),
        }
        let mut writer = stream.try_clone().context("cloning the socket")?;
        write!(
            writer,
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: Upgrade\r\nUpgrade: {ROUTE_STREAM_PROTOCOL}\r\n\r\n"
        )
        .context("sending the upgrade request")?;

        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .context("reading the upgrade answer")?;
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .context("the server did not answer with HTTP")?;
        let mut content_length = 0_usize;
        loop {
            let mut line = String::new();
            let read = reader
                .read_line(&mut line)
                .context("reading the upgrade answer")?;
            if read == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
        if status != 101 {
            let mut body = vec![0_u8; content_length.min(1 << 20)];
            let _ = reader.read_exact(&mut body);
            return Err(ClientError::from_body(status, &body));
        }
        Ok(Self {
            reader,
            writer,
            window: options.max_in_flight.max(1),
            scratch: Vec::new(),
        })
    }

    /// Writes the frames in one call.
    pub fn send(&mut self, frames: &[RouteRequestFrame]) -> Result<(), ClientError> {
        self.scratch.clear();
        self.scratch.reserve(frames.len() * REQUEST_FRAME_LEN);
        for frame in frames {
            frame.encode_into(&mut self.scratch);
        }
        self.writer
            .write_all(&self.scratch)
            .context("writing route frames")?;
        Ok(())
    }

    /// Reads the next answer, whichever request it belongs to.
    pub fn recv(&mut self) -> Result<RouteResponseFrame, ClientError> {
        let mut header = [0_u8; RESPONSE_HEADER_LEN];
        self.reader
            .read_exact(&mut header)
            .context("reading a route answer")?;
        let (mut frame, extra_len) = RouteResponseFrame::decode_header(&header);
        if extra_len > 0 {
            frame.extra = vec![0_u8; extra_len];
            self.reader
                .read_exact(&mut frame.extra)
                .context("reading a route answer")?;
        }
        Ok(frame)
    }

    /// Whether a whole answer header is already buffered.
    fn answer_buffered(&self) -> bool {
        self.reader.buffer().len() >= RESPONSE_HEADER_LEN
    }

    /// One route: sends a frame and waits for its answer. An error status
    /// becomes an `Err`.
    pub fn route(&mut self, pair: [f64; 4]) -> Result<RouteResponseFrame, ClientError> {
        self.send(&[RouteRequestFrame::route(0, pair)])?;
        let frame = self.recv()?;
        if frame.status == STATUS_ERROR {
            return Err(error_of(&frame));
        }
        Ok(frame)
    }

    /// Routes every pair over this connection, keeping up to
    /// `max_in_flight` requests outstanding. Answer `i` belongs to pair `i`.
    /// The first error status ends the call.
    pub fn route_many(
        &mut self,
        pairs: &[[f64; 4]],
    ) -> Result<Vec<RouteResponseFrame>, ClientError> {
        if u32::try_from(pairs.len()).is_err() {
            return Err(ClientError::from(anyhow::anyhow!("too many pairs")));
        }
        let mut answers: Vec<Option<RouteResponseFrame>> = vec![None; pairs.len()];
        let (mut sent, mut received) = (0_usize, 0_usize);
        let mut frames = Vec::with_capacity(self.window);
        while received < pairs.len() {
            let room = self.window - (sent - received);
            let end = (sent + room).min(pairs.len());
            if end > sent {
                frames.clear();
                frames.extend(
                    (sent..end).map(|index| RouteRequestFrame::route(index as u32, pairs[index])),
                );
                self.send(&frames)?;
                sent = end;
            }
            // Wait for one answer, then take the ones that came with it.
            loop {
                let frame = self.recv()?;
                if frame.status == STATUS_ERROR {
                    return Err(error_of(&frame));
                }
                let slot = answers
                    .get_mut(frame.id as usize)
                    .context("the server answered an unknown request id")?;
                if slot.replace(frame).is_none() {
                    received += 1;
                }
                if received >= pairs.len() || !self.answer_buffered() {
                    break;
                }
            }
        }
        Ok(answers.into_iter().flatten().collect())
    }

    /// Tells the server that no more requests follow. Answers still
    /// outstanding can be read afterwards.
    pub fn finish(&mut self) -> Result<(), ClientError> {
        self.writer
            .shutdown(std::net::Shutdown::Write)
            .context("closing the sending side")?;
        Ok(())
    }
}

fn error_of(frame: &RouteResponseFrame) -> ClientError {
    ClientError {
        status: Some(400),
        message: String::from_utf8_lossy(&frame.extra).into_owned(),
        diagnostics: serde_json::Value::Null,
    }
}
