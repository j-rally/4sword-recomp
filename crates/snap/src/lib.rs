//! Save-state serialization.
//!
//! One function per type both saves and loads (`Snap::field`), so the two directions can never get
//! out of step. The stream is a flat little-endian byte buffer with named section markers, checked
//! on load so a layout mismatch fails loudly instead of loading garbage.

pub struct Snap {
    buf: Vec<u8>,
    pos: usize,
    loading: bool,
    error: Option<String>,
    /// Format version of the stream (set by the owner; lets newer code read older states).
    pub version: u32,
}

impl Snap {
    pub fn saver() -> Snap {
        Snap::saver_into(Vec::with_capacity(64 << 20))
    }
    /// Save into `buf` (emptied first; its memory is reused, which is much faster than fresh).
    pub fn saver_into(mut buf: Vec<u8>) -> Snap {
        buf.clear();
        Snap { buf, pos: 0, loading: false, error: None, version: u32::MAX }
    }
    pub fn loader(buf: Vec<u8>) -> Snap {
        Snap { buf, pos: 0, loading: true, error: None, version: u32::MAX }
    }
    pub fn is_loading(&self) -> bool {
        self.loading
    }
    /// Finish saving: the serialized bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
    /// Finish loading: an error if any field was missing, a marker mismatched or bytes are left over.
    pub fn finish(self) -> Result<(), String> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.loading && self.pos != self.buf.len() {
            return Err(format!("{} trailing bytes", self.buf.len() - self.pos));
        }
        Ok(())
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    /// Raw bytes in place: written when saving, overwritten when loading.
    pub fn bytes(&mut self, b: &mut [u8]) {
        if self.loading {
            match self.buf.get(self.pos..self.pos + b.len()) {
                Some(src) if self.error.is_none() => b.copy_from_slice(src),
                _ => self.fail(format!("state ends early at {}", self.pos)),
            }
            self.pos += b.len();
        } else {
            self.buf.extend_from_slice(b);
        }
    }

    /// A named marker: catches state layout mismatches at the section where they happen.
    pub fn section(&mut self, name: &str) {
        let mut tag = [0u8; 8];
        let n = name.len().min(8);
        tag[..n].copy_from_slice(&name.as_bytes()[..n]);
        let want = tag;
        self.bytes(&mut tag);
        if self.loading && tag != want && self.error.is_none() {
            self.fail(format!("state layout mismatch at section '{name}'"));
        }
    }

    pub fn field<T: Field + ?Sized>(&mut self, v: &mut T) {
        v.snap(self);
    }
}

/// A type that can be saved and loaded in place.
pub trait Field {
    fn snap(&mut self, s: &mut Snap);
    /// Slices of this type: element by element unless the type has a bulk form.
    fn snap_slice(v: &mut [Self], s: &mut Snap)
    where
        Self: Sized,
    {
        for x in v {
            x.snap(s);
        }
    }
    /// A fresh element for growing a `Vec` while loading.
    fn blank() -> Self
    where
        Self: Sized,
    {
        unreachable!("this type cannot be created while loading")
    }
}

macro_rules! num {
    ($($t:ty),*) => {$(
        impl Field for $t {
            fn snap(&mut self, s: &mut Snap) {
                let mut b = self.to_le_bytes();
                s.bytes(&mut b);
                *self = <$t>::from_le_bytes(b);
            }
            fn blank() -> Self { 0 as $t }
        }
    )*};
}
num!(u16, u32, u64, i8, i16, i32, i64, f32, f64);

impl Field for u8 {
    fn snap(&mut self, s: &mut Snap) {
        s.bytes(std::slice::from_mut(self));
    }
    fn snap_slice(v: &mut [u8], s: &mut Snap) {
        s.bytes(v);
    }
    fn blank() -> Self {
        0
    }
}

impl Field for usize {
    fn snap(&mut self, s: &mut Snap) {
        let mut v = *self as u64;
        v.snap(s);
        *self = v as usize;
    }
    fn blank() -> Self {
        0
    }
}

impl Field for bool {
    fn snap(&mut self, s: &mut Snap) {
        let mut b = *self as u8;
        b.snap(s);
        *self = b != 0;
    }
    fn blank() -> Self {
        false
    }
}

impl<T: Field, const N: usize> Field for [T; N] {
    fn snap(&mut self, s: &mut Snap) {
        T::snap_slice(self, s);
    }
    fn blank() -> Self {
        std::array::from_fn(|_| T::blank())
    }
}

impl<T: Field> Field for [T] {
    fn snap(&mut self, s: &mut Snap) {
        // Fixed-size storage (e.g. RAM): the length is checked, not changed.
        let mut n = self.len() as u64;
        n.snap(s);
        if n as usize != self.len() {
            s.fail(format!("slice length {} in state, {} here", n, self.len()));
            return;
        }
        T::snap_slice(self, s);
    }
}

impl<T: Field> Field for Vec<T> {
    fn snap(&mut self, s: &mut Snap) {
        let mut n = self.len() as u64;
        n.snap(s);
        if s.is_loading() {
            if n > (1 << 30) || s.error().is_some() {
                s.fail("bad vector length".into());
                return;
            }
            self.clear();
            self.resize_with(n as usize, T::blank);
        }
        T::snap_slice(self, s);
    }
    fn blank() -> Self {
        Vec::new()
    }
}

impl<T: Field + ?Sized> Field for Box<T> {
    fn snap(&mut self, s: &mut Snap) {
        (**self).snap(s);
    }
    fn blank() -> Self {
        unreachable!("boxed fields are snapped in place")
    }
}

impl<T: Field> Field for Option<T> {
    fn snap(&mut self, s: &mut Snap) {
        let mut some = self.is_some();
        some.snap(s);
        if s.is_loading() {
            *self = if some { Some(T::blank()) } else { None };
        }
        if let Some(v) = self {
            v.snap(s);
        }
    }
    fn blank() -> Self {
        None
    }
}

impl<A: Field, B: Field> Field for (A, B) {
    fn snap(&mut self, s: &mut Snap) {
        self.0.snap(s);
        self.1.snap(s);
    }
    fn blank() -> Self {
        (A::blank(), B::blank())
    }
}

impl<A: Field, B: Field, C: Field> Field for (A, B, C) {
    fn snap(&mut self, s: &mut Snap) {
        self.0.snap(s);
        self.1.snap(s);
        self.2.snap(s);
    }
    fn blank() -> Self {
        (A::blank(), B::blank(), C::blank())
    }
}

impl<A: Field, B: Field, C: Field, D: Field> Field for (A, B, C, D) {
    fn snap(&mut self, s: &mut Snap) {
        self.0.snap(s);
        self.1.snap(s);
        self.2.snap(s);
        self.3.snap(s);
    }
    fn blank() -> Self {
        (A::blank(), B::blank(), C::blank(), D::blank())
    }
}

/// Implements `Field` for a struct by listing its fields: `snap_fields!(Type { a, b, c });`
/// The type must implement `Default` (used for blank elements when loading vectors of it).
#[macro_export]
macro_rules! snap_fields {
    ($t:ty { $($f:ident),* $(,)? }) => {
        impl $crate::Field for $t {
            fn snap(&mut self, s: &mut $crate::Snap) {
                $( s.field(&mut self.$f); )*
            }
            fn blank() -> Self { Default::default() }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Debug, PartialEq, Clone)]
    struct T {
        a: u32,
        b: [u8; 3],
        c: Vec<(u16, bool)>,
        d: Option<Vec<u8>>,
        e: f64,
    }
    snap_fields!(T { a, b, c, d, e });

    #[test]
    fn round_trip() {
        let mut x = T { a: 7, b: [1, 2, 3], c: vec![(9, true), (10, false)], d: Some(vec![5; 9]), e: -1.5 };
        let mut s = Snap::saver();
        s.section("t");
        s.field(&mut x);
        let bytes = s.into_bytes();
        let mut y = T::default();
        let mut l = Snap::loader(bytes);
        l.section("t");
        l.field(&mut y);
        l.finish().unwrap();
        assert_eq!(x, y);
    }

    #[test]
    fn mismatch_detected() {
        let mut s = Snap::saver();
        s.section("aaa");
        let mut l = Snap::loader(s.into_bytes());
        l.section("bbb");
        assert!(l.finish().is_err());
        let mut l = Snap::loader(vec![1, 2]);
        let mut v = 0u32;
        l.field(&mut v);
        assert!(l.finish().is_err());
    }

    #[test]
    fn fixed_slice_length_checked() {
        let mut a = vec![1u8; 4].into_boxed_slice();
        let mut s = Snap::saver();
        s.field(&mut a);
        let mut b = vec![0u8; 5].into_boxed_slice();
        let mut l = Snap::loader(s.into_bytes());
        l.field(&mut b);
        assert!(l.finish().is_err());
    }
}

/// Snaps the listed fields of `self` in order: `snap::fields!(s, self; a, b, c);`
#[macro_export]
macro_rules! fields {
    ($s:expr, $this:ident; $($f:ident),* $(,)?) => { $( $s.field(&mut $this.$f); )* };
}
