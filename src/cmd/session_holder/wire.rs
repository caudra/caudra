use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use caudra_storage::id::SessionId;
use color_eyre::Result;
use color_eyre::eyre::ensure;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::transport;

const VERSION: u32 = 1;
const MAX_CONTROL: usize = 8 * 1024 * 1024;
const HANDOFF: Duration = Duration::from_secs(90);
pub(super) const TIMEOUT: Duration = Duration::from_secs(3);
const TRANSITION: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Handoff(super::handoff::Handoff),
    Live(SessionId, super::live::Query),
    Status,
    Watch,
    Load(SessionId),
    Stop {
        force: bool,
        sleep: bool,
    },
    Chat {
        controller: Option<String>,
        max_line: usize,
    },
    Native {
        session: SessionId,
        controller: String,
        read_only: bool,
    },
}

#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Status {
    pub session: Option<SessionId>,
    pub busy: bool,
    pub pid: u32,
    pub build: String,
    pub version: String,
}

type Reply = Result<Status, String>;

pub(super) fn frame(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; 4];
    serde_json::to_writer(&mut bytes, value)?;
    let size = u32::try_from(bytes.len() - 4)?;
    bytes[..4].copy_from_slice(&size.to_be_bytes());
    Ok(bytes)
}

pub(super) fn receive<T: DeserializeOwned>(mut stream: &UnixStream) -> Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let size = u32::from_be_bytes(length) as usize;
    ensure!(size <= MAX_CONTROL, "Session host message too large");
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn accept(stream: &UnixStream, expected: &str) -> Result<Request> {
    transport::check_peer(stream)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let (version, generation, request): (u32, String, Request) = receive(stream)?;
    ensure!(
        version == VERSION && generation == expected,
        "Wrong session host or protocol version"
    );
    Ok(request)
}

pub(super) fn reply(mut stream: &UnixStream, result: Reply) -> Result<()> {
    stream.write_all(&frame(&(VERSION, result))?)?;
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    Ok(())
}

pub(super) fn ask(dir: &Path, generation: &str, request: Request) -> Result<(Status, UnixStream)> {
    let mut stream = transport::connect(dir, generation)?;
    transport::check_peer(&stream)?;
    let timeout = match request {
        Request::Handoff(_) => HANDOFF,
        Request::Stop { .. } | Request::Load(_) => TRANSITION,
        _ => TIMEOUT,
    };
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(&frame(&(VERSION, generation, &request))?)?;
    let (version, result): (u32, Reply) = receive(&stream)?;
    ensure!(
        version == VERSION,
        "Incompatible session host. Stop it with the original Caudra build."
    );
    let status = result.map_err(color_eyre::Report::msg)?;
    if matches!(
        request,
        Request::Chat { .. } | Request::Native { .. } | Request::Watch
    ) {
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
    }
    Ok((status, stream))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use test_case::test_case;

    use super::{Request, VERSION, accept, frame};

    const CURRENT: &str = "current";

    #[test_case(VERSION, "previous" ; "stale_generation")]
    #[test_case(VERSION + 1, CURRENT ; "incompatible_protocol")]
    fn refuses_wrong_recipient(version: u32, generation: &str) {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .write_all(
                &frame(&(
                    version,
                    generation,
                    Request::Stop {
                        force: true,
                        sleep: false,
                    },
                ))
                .unwrap(),
            )
            .unwrap();
        assert!(accept(&server, CURRENT).is_err());
    }

    #[test]
    fn refuses_oversized_request_before_reading_body() {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(accept(&server, CURRENT).is_err());
    }
}
