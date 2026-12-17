//! First-fit range bookkeeping for the VMEM heap: plain arithmetic, tested on the PC.

/// The first-fit bookkeeping, separate from the memory so it is testable on the PC.
#[derive(Debug)]
pub struct FreeList {
    /// Free ranges as (offset, size), sorted by offset, never adjacent (merged on free).
    free: Vec<(u32, u32)>,
    size: u32,
    used: u32,
    peak: u32,
}

impl FreeList {
    pub fn new(size: u32) -> Self {
        Self {
            free: vec![(0, size)],
            size,
            used: 0,
            peak: 0,
        }
    }

    /// An aligned range of `size` bytes; `align` is a power of two.
    pub fn alloc(&mut self, size: u32, align: u32) -> Option<(u32, u32)> {
        debug_assert!(align.is_power_of_two());
        let size = size.max(1);
        for i in 0..self.free.len() {
            let (start, len) = self.free[i];
            let aligned = (start + align - 1) & !(align - 1);
            let pad = aligned - start;
            if len < pad || len - pad < size {
                continue;
            }
            // The padding before the allocation stays free; so does the tail after it.
            let tail = len - pad - size;
            let mut replacement = Vec::with_capacity(2);
            if pad > 0 {
                replacement.push((start, pad));
            }
            if tail > 0 {
                replacement.push((aligned + size, tail));
            }
            self.free.splice(i..=i, replacement);
            self.used += size;
            self.peak = self.peak.max(self.used);
            return Some((aligned, size));
        }
        None
    }

    pub fn free(&mut self, offset: u32, size: u32) {
        let i = self.free.partition_point(|&(start, _)| start < offset);
        self.free.insert(i, (offset, size));
        self.used -= size;
        // Merge with the following range, then with the preceding one.
        if i + 1 < self.free.len() && offset + size == self.free[i + 1].0 {
            self.free[i].1 += self.free[i + 1].1;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == offset {
            self.free[i - 1].1 += self.free[i].1;
            self.free.remove(i);
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }
    pub fn used(&self) -> u32 {
        self.used
    }
    pub fn peak(&self) -> u32 {
        self.peak
    }

    pub fn largest_free(&self) -> u32 {
        self.free.iter().map(|&(_, len)| len).max().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::FreeList;

    #[test]
    fn allocations_align_and_freed_ranges_merge_back() {
        let mut list = FreeList::new(1024);
        let a = list.alloc(10, 1).unwrap();
        let b = list.alloc(100, 256).unwrap();
        assert_eq!(a, (0, 10));
        assert_eq!(b, (256, 100));
        assert_eq!(list.used(), 110);
        list.free(a.0, a.1);
        list.free(b.0, b.1);
        assert_eq!(list.free, vec![(0, 1024)]);
        assert_eq!(list.peak(), 110);
        assert!(list.alloc(2000, 1).is_none());
    }
}
