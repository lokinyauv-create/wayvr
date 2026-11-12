use std::{
    collections::VecDeque,
    io::Read,
    os::{fd::AsFd, unix::net::UnixStream},
};

use crate::subsystem::monado_metrics::proto;

pub struct MonadoMetricsFd {
    stream_reader: UnixStream,
    #[allow(dead_code)]
    stream_writer: UnixStream,

    records: VecDeque<proto::Record>,
    /// bytes read but not decoded yet (a message can arrive in pieces)
    pending: Vec<u8>,
}

const RECORD_QUEUE_SIZE: usize = 500;

impl MonadoMetricsFd {
    pub fn new(monado: &mut libmonado::Monado) -> anyhow::Result<Self> {
        let (stream_reader, stream_writer) = std::os::unix::net::UnixStream::pair()?;
        stream_writer.set_nonblocking(true)?;
        stream_reader.set_nonblocking(true)?;

        monado.push_metrics_fd(stream_writer.as_fd(), true)?;

        Ok(Self {
            stream_reader,
            stream_writer,
            records: VecDeque::new(),
            pending: Vec::new(),
        })
    }

    fn parse_message(&mut self, record: proto::Record) {
        self.records.push_back(record);
        if self.records.len() >= RECORD_QUEUE_SIZE {
            self.records.pop_front();
        }
    }

    pub fn dump_records(&mut self) -> Vec<proto::Record> {
        let records = std::mem::take(&mut self.records);
        records.into_iter().collect()
    }

    pub fn is_full(&self) -> bool {
        self.records.len() >= RECORD_QUEUE_SIZE - 1
    }

    // called every frame
    pub fn update(&mut self) {
        let mut buf: [u8; 4096] = [0; 4096];

        while let Ok(byte_count) = self.stream_reader.read(&mut buf) {
            if byte_count == 0 {
                break;
            }
            self.pending.extend_from_slice(&buf[..byte_count]);
        }

        let mut consumed = 0;
        loop {
            let mut cursor = &self.pending[consumed..];
            if cursor.is_empty() {
                break;
            }
            let before = cursor.len();
            match <proto::Record as prost::Message>::decode_length_delimited(&mut cursor) {
                Ok(record) => {
                    consumed += before - cursor.len();
                    self.parse_message(record);
                }
                // the rest of the message has not arrived yet
                Err(_) => break,
            }
        }
        self.pending.drain(..consumed);
        // never let a broken stream grow without bound
        if self.pending.len() > 1 << 20 {
            self.pending.clear();
        }
    }
}
