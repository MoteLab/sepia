use std::collections::HashMap;
use std::hash::Hash;

struct Node<K, V> {
    key: K,
    value: V,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Safe O(1) byte-budgeted LRU cache backed by an indexed slab.
pub(crate) struct ByteLru<K, V> {
    max_bytes: usize,
    cur_bytes: usize,
    hits: u64,
    misses: u64,
    index: HashMap<K, usize>,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<K: Copy + Eq + Hash, V> ByteLru<K, V> {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            hits: 0,
            misses: 0,
            index: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    pub(crate) fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub(crate) fn cur_bytes(&self) -> usize {
        self.cur_bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    pub(crate) fn hits(&self) -> u64 {
        self.hits
    }

    pub(crate) fn misses(&self) -> u64 {
        self.misses
    }

    pub(crate) fn clear(&mut self) {
        self.index.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = None;
        self.tail = None;
        self.cur_bytes = 0;
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        if let Some(&slot) = self.index.get(key) {
            self.hits += 1;
            self.move_to_front(slot);
            Some(&self.nodes[slot].as_ref().unwrap().value)
        } else {
            self.misses += 1;
            None
        }
    }

    pub(crate) fn insert(&mut self, key: K, value: V, bytes: usize) {
        if bytes > self.max_bytes {
            return;
        }
        if let Some(&slot) = self.index.get(&key) {
            let node = self.nodes[slot].as_mut().unwrap();
            self.cur_bytes = self.cur_bytes.saturating_sub(node.bytes);
            node.value = value;
            node.bytes = bytes;
            self.cur_bytes += bytes;
            self.move_to_front(slot);
            self.evict_to_bytes(self.max_bytes);
            return;
        }

        let slot = if let Some(reused) = self.free.pop() {
            self.nodes[reused] = Some(Node {
                key,
                value,
                bytes,
                prev: None,
                next: self.head,
            });
            reused
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(Node {
                key,
                value,
                bytes,
                prev: None,
                next: self.head,
            }));
            slot
        };

        if let Some(old_head) = self.head {
            self.nodes[old_head].as_mut().unwrap().prev = Some(slot);
        } else {
            self.tail = Some(slot);
        }
        self.head = Some(slot);
        self.index.insert(key, slot);
        self.cur_bytes += bytes;
        self.evict_to_bytes(self.max_bytes);
    }

    pub(crate) fn evict_to_bytes(&mut self, target_bytes: usize) {
        while self.cur_bytes > target_bytes
            && let Some(slot) = self.tail
        {
            let node = self.nodes[slot].take().unwrap();
            self.tail = node.prev;
            if let Some(prev) = node.prev {
                self.nodes[prev].as_mut().unwrap().next = None;
            } else {
                self.head = None;
            }
            self.index.remove(&node.key);
            self.cur_bytes = self.cur_bytes.saturating_sub(node.bytes);
            self.free.push(slot);
        }
    }

    fn move_to_front(&mut self, slot: usize) {
        if self.head == Some(slot) {
            return;
        }
        let (prev, next) = {
            let node = self.nodes[slot].as_ref().unwrap();
            (node.prev, node.next)
        };
        if let Some(p) = prev {
            self.nodes[p].as_mut().unwrap().next = next;
        }
        if let Some(n) = next {
            self.nodes[n].as_mut().unwrap().prev = prev;
        } else {
            self.tail = prev;
        }
        if let Some(old_head) = self.head {
            self.nodes[old_head].as_mut().unwrap().prev = Some(slot);
        }
        let node = self.nodes[slot].as_mut().unwrap();
        node.prev = None;
        node.next = self.head;
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
    }
}
