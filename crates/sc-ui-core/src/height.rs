//! Pixel geometry belongs to the host. Index n is the half-open end sentinel.
#[derive(Default, Debug)]
pub struct HeightIndex {
    tree: Vec<u64>,
}

impl HeightIndex {
    pub fn new(heights: impl IntoIterator<Item = u32>) -> Self {
        let mut index = Self::default();
        for height in heights {
            index.push(height);
        }
        index
    }

    pub fn push(&mut self, height: u32) {
        let end = self.tree.len() + 1;
        let begin = end & (end - 1);
        let previous = self.prefix(end - 1) - self.prefix(begin);
        self.tree.push(previous + u64::from(height));
    }

    pub fn prefix(&self, count: usize) -> u64 {
        let mut i = count.min(self.tree.len());
        let mut sum = 0;
        while i > 0 {
            sum += self.tree[i - 1];
            i &= i - 1;
        }
        sum
    }

    pub fn total(&self) -> u64 {
        self.prefix(self.tree.len())
    }

    pub fn update(&mut self, index: usize, height: u32) {
        if index >= self.tree.len() {
            return;
        }
        let mut i = index + 1;
        let old = self.prefix(i) - self.prefix(index);
        while i <= self.tree.len() {
            self.tree[i - 1] = self.tree[i - 1] - old + u64::from(height);
            i += i.isolate_lowest_one();
        }
    }

    pub fn locate(&self, mut pixel: u64) -> usize {
        let mut at = 0;
        let mut step = self.tree.len().next_power_of_two();
        while step != 0 {
            let next = at + step;
            if next <= self.tree.len() && self.tree[next - 1] <= pixel {
                pixel -= self.tree[next - 1];
                at = next;
            }
            step >>= 1;
        }
        at
    }
}

#[test]
fn hundred_thousand_variable_rows() {
    let mut heights: Vec<u32> = (0..100_000).map(|n| 20 + n % 91).collect();
    let mut index = HeightIndex::new(heights.iter().copied());
    for n in (0..heights.len()).step_by(7) {
        heights[n] = 300;
        index.update(n, 300);
    }
    let mut pixel = 0;
    for (i, height) in heights.into_iter().enumerate() {
        assert_eq!(index.prefix(i), pixel);
        assert_eq!(index.locate(pixel), i);
        pixel += u64::from(height);
        assert_eq!(index.locate(pixel - 1), i);
    }
    assert_eq!(index.total(), pixel);
    assert_eq!(index.locate(pixel), 100_000);
    assert_eq!(HeightIndex::default().locate(0), 0);
}
