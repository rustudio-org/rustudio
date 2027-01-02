/// A binary heap with the smallest cost on top. Which of equal ones comes first
/// follows from the way it sifts (Floyd's: a gap sinks to the bottom, and what
/// fills it rises), and the pieces of symmetric meshes depend on that.
pub struct Heap<T>(Vec<(f32, T)>);

impl<T> Default for Heap<T> {
    fn default() -> Self {
        Heap(Vec::new())
    }
}

impl<T: Copy> Heap<T> {
    fn rise(&mut self, mut i: usize) {
        let new = self.0[i];
        while i > 0 && new.0 < self.0[(i - 1) / 2].0 {
            self.0[i] = self.0[(i - 1) / 2];
            i = (i - 1) / 2;
        }
        self.0[i] = new;
    }

    pub fn push(&mut self, cost: f32, o: T) {
        self.0.push((cost, o));
        self.rise(self.0.len() - 1);
    }

    pub fn pop(&mut self) -> Option<T> {
        let top = self.0.first()?.1;
        // The gap at the top sinks to the bottom, and the last one fills it.
        let n = self.0.len();
        let mut gap = 0;
        while 2 * gap + 1 < n {
            let mut child = 2 * gap + 1;
            if child + 1 < n && self.0[child + 1].0 < self.0[child].0 {
                child += 1;
            }
            self.0[gap] = self.0[child];
            gap = child;
        }
        let last = self.0.pop()?;
        if gap < self.0.len() {
            self.0[gap] = last;
            self.rise(gap);
        }
        Some(top)
    }

    /// The top one, and then the others as they lie.
    pub fn as_slice(&self) -> &[(f32, T)] {
        &self.0
    }
}
