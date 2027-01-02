use std::ops::{Index, IndexMut};

pub const NONE: u32 = u32::MAX;

/// A circular list. Its members keep their numbers until they are removed.
#[derive(Clone)]
pub struct Ring<T> {
    members: Vec<Member<T>>,
    unused: Vec<u32>,
    pub head: u32,
}

#[derive(Clone)]
struct Member<T> {
    next: u32,
    before: u32,
    of: T,
}

impl<T> Default for Ring<T> {
    fn default() -> Self {
        Ring { members: Vec::new(), unused: Vec::new(), head: NONE }
    }
}

impl<T> Index<u32> for Ring<T> {
    type Output = T;
    fn index(&self, i: u32) -> &T {
        &self.members[i as usize].of
    }
}

impl<T> IndexMut<u32> for Ring<T> {
    fn index_mut(&mut self, i: u32) -> &mut T {
        &mut self.members[i as usize].of
    }
}

impl<T> Ring<T> {
    pub fn len(&self) -> usize {
        self.members.len() - self.unused.len()
    }

    pub fn next(&self, i: u32) -> u32 {
        self.members[i as usize].next
    }

    pub fn before(&self, i: u32) -> u32 {
        self.members[i as usize].before
    }

    /// Puts it after the head and makes it the head.
    pub fn add(&mut self, of: T) -> u32 {
        let new = self.unused.pop().unwrap_or(self.members.len() as u32);
        let (before, next) = if self.head == NONE { (new, new) } else { (self.head, self.next(self.head)) };
        let member = Member { next, before, of };
        if new as usize == self.members.len() {
            self.members.push(member);
        } else {
            self.members[new as usize] = member;
        }
        self.members[before as usize].next = new;
        self.members[next as usize].before = new;
        self.head = new;
        new
    }

    /// The one after it becomes the head if it was the head.
    pub fn remove(&mut self, i: u32) {
        let Member { next, before, .. } = self.members[i as usize];
        self.members[before as usize].next = next;
        self.members[next as usize].before = before;
        self.unused.push(i);
        if self.head == i {
            self.head = if next == i { NONE } else { next };
        }
    }

    /// Their numbers, from the head on.
    pub fn numbers(&self) -> impl Iterator<Item = u32> + '_ {
        let mut at = self.head;
        (0..self.len()).map(move |_| {
            let next = self.next(at);
            std::mem::replace(&mut at, next)
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.numbers().map(|i| &self[i])
    }
}
