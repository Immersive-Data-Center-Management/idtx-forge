//! Single-attempt ownership cells and fixed queues. No OS mutex, allocation,
//! retry loop, or final-reference reclamation on a critical-path operation.

use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Slot<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: one successful Acquire CAS owns the value exclusively until the guard's
// Release store. A failed CAS never accesses the value. T cannot escape a guard.
unsafe impl<T: Send> Sync for Slot<T> {}
unsafe impl<T: Send> Send for Slot<T> {}

impl<T> Slot<T> {
    pub fn new(value: T) -> Self {
        Self { taken: AtomicBool::new(false), value: UnsafeCell::new(value) }
    }
    pub fn try_get(&self) -> Option<Guard<'_, T>> {
        self.taken.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok().map(|_| Guard(self))
    }
}

pub struct Guard<'a, T>(&'a Slot<T>);
impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this guard owns the cell; its reference cannot outlive the guard.
        unsafe { &*self.0.value.get() }
    }
}
impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the successful CAS grants exclusive access, including writers.
        unsafe { &mut *self.0.value.get() }
    }
}
impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) { self.0.taken.store(false, Ordering::Release); }
}

struct Ring<T: Copy> { data: Box<[Option<T>]>, head: usize, len: usize }
pub struct Queue<T: Copy>(Slot<Ring<T>>);
impl<T: Copy> Queue<T> {
    /// Provision before publishing the service. Push/pop never grow this storage.
    pub fn new(capacity: usize) -> Self {
        Self(Slot::new(Ring { data: vec![None; capacity].into_boxed_slice(), head: 0, len: 0 }))
    }
    pub fn push(&self, value: T) -> bool {
        let Some(mut ring) = self.0.try_get() else { return false };
        if ring.len == ring.data.len() { return false; }
        let tail = (ring.head + ring.len) % ring.data.len();
        ring.data[tail] = Some(value);
        ring.len += 1;
        true
    }
    pub fn pop(&self) -> Option<T> {
        let mut ring = self.0.try_get()?;
        if ring.len == 0 { return None; }
        let head = ring.head;
        let value = ring.data[head].take();
        ring.head = (head + 1) % ring.data.len();
        ring.len -= 1;
        value
    }
    /// Transactional consumption. A failed retention/validation leaves the
    /// original message at the head, preserving FIFO under contention.
    pub fn pop_with<E>(&self, accept: impl FnOnce(T) -> Result<(), E>) -> Result<Option<T>, E> {
        let Some(mut ring) = self.0.try_get() else { return Ok(None) };
        if ring.len == 0 { return Ok(None); }
        let head = ring.head;
        let value = ring.data[head].expect("occupied queue head");
        accept(value)?;
        ring.data[head] = None;
        ring.head = (head + 1) % ring.data.len();
        ring.len -= 1;
        Ok(Some(value))
    }
    pub fn len(&self) -> Option<usize> { self.0.try_get().map(|ring| ring.len) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_and_contended_handoffs_return_without_progress_from_the_owner() {
        let q = Queue::new(2);
        assert!(q.push(1)); assert!(q.push(2)); assert!(!q.push(3));
        let guard = q.0.try_get().unwrap();
        assert!(!q.push(3)); assert_eq!(q.pop(), None);
        drop(guard);
        assert_eq!(q.pop(), Some(1)); assert!(q.push(3));
        assert_eq!(q.pop(), Some(2)); assert_eq!(q.pop(), Some(3));
    }
    #[test]
    fn concurrent_transfers_preserve_ownership_and_order() {
        let q = std::sync::Arc::new(Queue::new(8));
        let tx = q.clone();
        let producer = std::thread::spawn(move || {
            for i in 0..10_000 { while !tx.push(i) { std::thread::yield_now(); } }
        });
        for i in 0..10_000 {
            let actual = loop { if let Some(v) = q.pop() { break v; } std::thread::yield_now(); };
            assert_eq!(i, actual);
        }
        producer.join().unwrap();
    }
}
