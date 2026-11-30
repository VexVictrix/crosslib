use crate::Error;
use std::sync::LazyLock;

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);

pub async fn fetch(url: &str) -> Result<Vec<u8>, Error> {
	if url.starts_with("http://") || url.starts_with("https://") {
		let res = CLIENT.get(url).send().await?;
		let status = res.status();
		if !status.is_success() {
			return Err(Error::Status(status.as_u16()));
		}
		return Ok(res.bytes().await?.into());
	}
	let path = url.strip_prefix("file://").unwrap_or(url);
	#[cfg(windows)] // file:///C:/foo -> C:/foo
	let path = path.strip_prefix('/').unwrap_or(path);
	Ok(std::fs::read(path)?)
}

impl From<reqwest::Error> for Error {
	fn from(e: reqwest::Error) -> Self {
		Error::Network(e.to_string())
	}
}
