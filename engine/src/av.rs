//! Fixed-capacity inline vector for small Copy items (no heap allocation in the solver's hot path).
#[derive(Clone, Copy)]
pub struct Av<T: Copy + Default, const N: usize> {
    len: usize,
    data: [T; N],
}

impl<T: Copy + Default, const N: usize> Default for Av<T, N> {
    fn default() -> Self {
        Av { len: 0, data: [T::default(); N] }
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> Av<T, N> {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }
    #[inline]
    pub fn push(&mut self, x: T) {
        assert!(self.len < N, "Av capacity {N} exceeded");
        self.data[self.len] = x;
        self.len += 1;
    }
    #[inline]
    pub fn truncate(&mut self, n: usize) {
        self.len = self.len.min(n);
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        &self.data[..self.len]
    }
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.data[..self.len]
    }
    #[inline]
    pub fn contains(&self, x: &T) -> bool {
        self.as_slice().contains(x)
    }
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }
    pub fn from_slice(s: &[T]) -> Self {
        let mut a = Self::new();
        for &x in s {
            a.push(x);
        }
        a
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> std::ops::Index<usize> for Av<T, N> {
    type Output = T;
    #[inline]
    fn index(&self, i: usize) -> &T {
        &self.as_slice()[i]
    }
}

impl<T: Copy + Default + PartialEq, const N: usize> std::ops::IndexMut<usize> for Av<T, N> {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut T {
        &mut self.as_mut_slice()[i]
    }
}
