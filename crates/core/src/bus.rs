use crate::event::Event;
use std::sync::Arc;
use tokio::sync::broadcast;

/// 进程内事件总线。接管层 publish，所有适配器 subscribe。
#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<Arc<Event>>,
}

impl Bus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn publish(&self, event: Event) {
        if let Err(err) = self.tx.send(Arc::new(event)) {
            tracing::debug!(error = %err, "事件总线无订阅者");
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }
}
