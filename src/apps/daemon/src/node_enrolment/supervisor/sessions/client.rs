use super::*;
use std::io;

pub(in crate::node_enrolment) struct Client {
    path: PathBuf,
    uid: u32,
}

impl Client {
    pub(in crate::node_enrolment) async fn installed() -> Result<Self, Failure> {
        #[cfg(not(target_os = "linux"))]
        return Err(Failure::Network);
        #[cfg(target_os = "linux")]
        {
            let (path, uid) =
                super::super::linux::socket_identity().map_err(|_| Failure::Network)?;
            Self::connect(path.into(), uid).await
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::node_enrolment) async fn connect(
        path: PathBuf,
        uid: u32,
    ) -> Result<Self, Failure> {
        let client = Self { path, uid };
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test(start_paused = true)]
    async fn supervisor_client_treats_a_lost_reply_and_wrong_request_as_uncertain() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("renewal.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let uid = rustix::process::geteuid().as_raw();
        let service = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let hello: Frame = super::super::super::super::read_frame(&mut socket, FRAME_LIMIT)
                .await
                .unwrap();
            assert!(matches!(hello, Frame::Hello(Hello { versions }) if versions == [VERSION]));
            write_frame(
                &mut socket,
                &Response {
                    version: VERSION,
                    request: None,
                    reply: Reply::Hello,
                },
                FRAME_LIMIT,
            )
            .await
            .unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            let list: Frame = super::super::super::super::read_frame(&mut socket, FRAME_LIMIT)
                .await
                .unwrap();
            let Frame::V2(list) = list else {
                panic!("missing versioned request");
            };
            assert!(matches!(list.operation, Operation::List { after: None }));
            write_frame(
                &mut socket,
                &Response {
                    version: VERSION,
                    request: Some(Uuid::new_v4()),
                    reply: Reply::Sessions {
                        sessions: vec![],
                        next: None,
                    },
                },
                FRAME_LIMIT,
            )
            .await
            .unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: Frame = super::super::super::super::read_frame(&mut socket, FRAME_LIMIT)
                .await
                .unwrap();
            tokio::time::sleep(EXCHANGE + EXCHANGE).await;
        };
        let request = async {
            let client = Client::connect(path, uid).await.unwrap();
            assert!(matches!(
                client.call(Operation::List { after: None }).await,
                Err(Failure::Network)
            ));
            let began = tokio::time::Instant::now();
            assert!(matches!(
                client.call(Operation::List { after: None }).await,
                Err(Failure::Network)
            ));
            assert_eq!(began.elapsed(), EXCHANGE);
        };
        tokio::join!(service, request);
    }
}
