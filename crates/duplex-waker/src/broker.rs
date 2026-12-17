//! The broker's waker routes, over the shared client.

use duplex_proto::{BrokerClient, waker};
use std::time::Duration;

pub use duplex_proto::BrokerError;
pub use duplex_proto::waker::{Report, Request};

pub trait Broker {
    fn requests(&self) -> Result<Vec<Request>, BrokerError>;
    fn started(&self, request_id: &str, report: &Report) -> Result<(), BrokerError>;
}

pub struct HttpBroker {
    client: BrokerClient,
    token: String,
}

impl HttpBroker {
    pub fn new(broker_url: &str, token: &str) -> Self {
        Self {
            client: BrokerClient::new(broker_url, Duration::from_secs(15))
                .declaring("host:waker", None),
            token: token.to_owned(),
        }
    }
}

impl HttpBroker {
    pub fn client(&self) -> &BrokerClient {
        &self.client
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Broker for HttpBroker {
    fn requests(&self) -> Result<Vec<Request>, BrokerError> {
        waker::requests(&self.client, &self.token)
    }

    fn started(&self, request_id: &str, report: &Report) -> Result<(), BrokerError> {
        waker::started(&self.client, &self.token, request_id, report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waker_declares_itself_a_host_unit() {
        let broker = HttpBroker::new("http://broker.test:8790", "t");
        assert_eq!(
            broker.client.declared(),
            [("Estate-Client", "host:waker".to_owned())]
        );
    }
}
