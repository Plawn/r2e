use pulsar::error::{ConsumerError, ProducerError};
use r2e_events::EventBusError;

/// Map a `pulsar::Error` structurally to an `EventBusError`.
pub fn map_pulsar_error(err: pulsar::Error) -> EventBusError {
    match &err {
        pulsar::Error::Connection(_)
        | pulsar::Error::ServiceDiscovery(_)
        | pulsar::Error::Consumer(ConsumerError::Connection(_))
        | pulsar::Error::Producer(ProducerError::Connection(_))
        | pulsar::Error::Authentication(_) => EventBusError::Connection(err.to_string()),
        _ => EventBusError::Other(err.to_string()),
    }
}
