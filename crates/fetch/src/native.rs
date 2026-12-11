//! The transport over sockets.

use std::time::Duration;

use anyhow::{Result, anyhow};

use crate::transport::{HttpMethod, HttpRequest, HttpResponse, HttpTransport};

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub connect: Duration,
    /// Until the headers of the answer are there.
    pub response: Duration,
    /// For the whole body; `None` waits without a limit.
    pub body: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(30),
            response: Duration::from_secs(60),
            body: None,
        }
    }
}

pub struct NativeTransport {
    agent: ureq::Agent,
}

impl NativeTransport {
    pub fn new(user_agent: &str, timeouts: Timeouts) -> Self {
        let agent = ureq::Agent::config_builder()
            .user_agent(user_agent)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(timeouts.connect))
            .timeout_recv_response(Some(timeouts.response))
            .timeout_recv_body(timeouts.body)
            .build()
            .into();
        Self { agent }
    }
}

impl HttpTransport for NativeTransport {
    fn exchange(&self, request: &HttpRequest) -> Result<HttpResponse> {
        let mut builder = match request.method {
            HttpMethod::Get => self.agent.get(&request.url),
            HttpMethod::Head => self.agent.head(&request.url),
        };
        if request.timeout.is_some() {
            builder = builder.config().timeout_global(request.timeout).build();
        }
        for header in &request.headers {
            builder = builder.header(&header.name, &header.value);
        }
        let response = builder.call().map_err(|error| anyhow!("{error}"))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
            })
            .collect();
        Ok(HttpResponse {
            status,
            url: request.url.clone(),
            headers,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}
