//! Lock-free single-producer single-consumer (SPSC) ring buffer wrappers for audio callbacks.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rtrb::{Consumer, Producer, RingBuffer};

/// Producer end of a lock-free `f32` audio ring buffer.
///
/// Designed for real-time OS audio callbacks: pushing never blocks and never
/// allocates on the heap. Any samples that exceed remaining capacity are dropped
/// and counted atomically.
#[derive(Debug)]
pub struct AudioRingProducer {
    producer: Producer<f32>,
    dropped: Arc<AtomicU64>,
}

/// Consumer end of a lock-free `f32` audio ring buffer.
#[derive(Debug)]
pub struct AudioRingConsumer {
    consumer: Consumer<f32>,
    dropped: Arc<AtomicU64>,
}

/// Creates a bounded lock-free SPSC ring buffer for `f32` audio samples.
///
/// Both the returned [`AudioRingProducer`] and [`AudioRingConsumer`] share an
/// atomic counter tracking how many samples were dropped due to buffer overflow.
#[must_use]
pub fn create_audio_ring(capacity_samples: usize) -> (AudioRingProducer, AudioRingConsumer) {
    let (producer, consumer) = RingBuffer::<f32>::new(capacity_samples);
    let dropped = Arc::new(AtomicU64::new(0));
    (
        AudioRingProducer {
            producer,
            dropped: Arc::clone(&dropped),
        },
        AudioRingConsumer { consumer, dropped },
    )
}

impl AudioRingProducer {
    /// Pushes as many samples from `samples` as currently fit without blocking or allocating.
    ///
    /// Samples beyond the available ring capacity are discarded, incrementing the shared
    /// drop counter. Returns the number of dropped samples from this call.
    pub fn push_slice_lossy(&mut self, samples: &[f32]) -> usize {
        let available = self.producer.slots();
        let to_write = samples.len().min(available);
        let dropped_now = samples.len() - to_write;

        if to_write > 0 {
            if let Ok(chunk) = self.producer.write_chunk_uninit(to_write) {
                chunk.fill_from_iter(samples[..to_write].iter().copied());
            } else {
                // Fallback if chunk acquisition fails concurrently; never blocks or allocates.
                let mut written = 0usize;
                for &sample in &samples[..to_write] {
                    if self.producer.push(sample).is_ok() {
                        written += 1;
                    } else {
                        break;
                    }
                }
                let actual_dropped = samples.len() - written;
                if actual_dropped > 0 {
                    self.dropped
                        .fetch_add(actual_dropped as u64, Ordering::Relaxed);
                }
                return actual_dropped;
            }
        }

        if dropped_now > 0 {
            self.dropped
                .fetch_add(dropped_now as u64, Ordering::Relaxed);
        }

        dropped_now
    }

    /// Returns the cumulative count of samples dropped by this ring buffer.
    #[must_use]
    pub fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl AudioRingConsumer {
    /// Pops up to `max_samples` available samples and appends them to `out`.
    ///
    /// Returns the number of samples appended to `out`.
    pub fn pop_into(&mut self, out: &mut Vec<f32>, max_samples: usize) -> usize {
        let to_read = self.consumer.slots().min(max_samples);
        if to_read == 0 {
            return 0;
        }

        if let Ok(chunk) = self.consumer.read_chunk(to_read) {
            let (first, second) = chunk.as_slices();
            out.extend_from_slice(first);
            out.extend_from_slice(second);
            chunk.commit_all();
            return to_read;
        }

        let mut popped = 0usize;
        while popped < max_samples {
            match self.consumer.pop() {
                Ok(sample) => {
                    out.push(sample);
                    popped += 1;
                }
                Err(_) => break,
            }
        }
        popped
    }

    /// Returns the number of samples currently queued and ready to be read.
    #[must_use]
    pub fn available(&self) -> usize {
        self.consumer.slots()
    }

    /// Returns the cumulative count of samples dropped on the producer side.
    #[must_use]
    pub fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}
