//! The HTTP client GPUI loads remote `img()` sources through. GPUI ships none
//! for native platforms, so this adapts the blocking client the backend
//! already uses, running each request on the `blocking` thread pool.

use std::future::Future;
use std::pin::Pin;

use gpui_kit::http_client::http::HeaderValue;
use gpui_kit::http_client::{AsyncBody, HttpClient, Request, Response, Url};

use crate::backend::error::AppResult;
use crate::backend::services::http_download;

pub struct ImageClient(reqwest::blocking::Client);

impl ImageClient {
    pub fn new() -> AppResult<Self> {
        http_download::file_client().map(Self)
    }
}

impl HttpClient for ImageClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    /// Image loads are plain GETs, so the request body is ignored and
    /// redirects are always followed.
    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = gpui_kit::Result<Response<AsyncBody>>> + Send>> {
        let client = self.0.clone();
        Box::pin(blocking::unblock(move || {
            let (head, _) = request.into_parts();
            let response = client
                .request(head.method, head.uri.to_string())
                .headers(head.headers)
                .send()?;
            let mut builder = Response::builder().status(response.status());
            if let Some(headers) = builder.headers_mut() {
                *headers = response.headers().clone();
            }
            Ok(builder.body(AsyncBody::from_reader(blocking::Unblock::new(response)))?)
        }))
    }
}
