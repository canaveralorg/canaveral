use super::*;
use std::io;

pub(in crate::node_enrolment) struct Client {
    path: PathBuf,
    uid: u32,
}

impl Client {
    pub(in crate::node_enrolment) async fn installed() -> Result<Self, Failure> {
        let (path, uid) = super::super::linux::socket_identity().map_err(|_| Failure::Network)?;
        let client = Self {
            path: path.into(),
            uid,
        };
        let hello = client
            .exchange(&Frame::Hello(Hello {
                versions: vec![VERSION],
            }))
            .await?;
        if hello.version != VERSION
            || hello.request.is_some()
            || !matches!(hello.reply, Reply::Hello)
        {
            return Err(Failure::Network);
        }
        Ok(client)
    }

    pub(in crate::node_enrolment) async fn call(
        &self,
        operation: Operation,
    ) -> Result<Reply, Failure> {
        let request = Uuid::new_v4();
        let frame = Frame::V2(Box::new(Versioned {
            version: VERSION,
            request,
            operation,
        }));
        let response = self.exchange(&frame).await?;
        if response.version != VERSION || response.request != Some(request) {
            return Err(Failure::Network);
        }
        Ok(response.reply)
    }

    async fn exchange(&self, frame: &Frame) -> Result<Response, Failure> {
        tokio::time::timeout(EXCHANGE, async {
            let mut socket = UnixStream::connect(&self.path).await.map_err(transport)?;
            if socket.peer_cred().map_err(transport)?.uid() != self.uid {
                return Err(Failure::Network);
            }
            write_frame(&mut socket, frame, FRAME_LIMIT).await?;
            super::super::super::read_frame(&mut socket, FRAME_LIMIT).await
        })
        .await
        .map_err(|_| Failure::Network)?
    }
}

fn transport(_: io::Error) -> Failure {
    Failure::Network
}
