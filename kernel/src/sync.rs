//! Locks for a kernel that never preempts itself.
//!
//! Only one thread runs kernel code at a time, and it gives up the processor
//! only in `sched::block`. A lock that is already taken is therefore always a
//! bug in the kernel, and is reported with both places. `block` checks that no
//! lock is held. When more processors join, the same rules hold under one big
//! lock around the kernel.
use core::cell::{Cell, UnsafeCell};
use core::ops::{Deref, DerefMut};
use core::panic::Location;

pub struct Mutex<T: ?Sized> {
    holder: Cell<Option<&'static Location<'static>>>,
    data: UnsafeCell<T>,
}
unsafe impl<T: ?Sized> Sync for Mutex<T> {}
unsafe impl<T: ?Sized> Send for Mutex<T> {}

pub static HELD: Global<u32> = Global::new(0);

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Self {
        Mutex { holder: Cell::new(None), data: UnsafeCell::new(v) }
    }
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}
impl<T: ?Sized> Mutex<T> {
    #[track_caller]
    #[inline]
    pub fn lock(&self) -> Guard<'_, T> {
        if let Some(h) = self.holder.get() {
            panic!("lock taken twice: held since {}, wanted at {}", h, Location::caller());
        }
        self.holder.set(Some(Location::caller()));
        *HELD.get() += 1;
        Guard { m: self }
    }
    pub fn is_locked(&self) -> bool {
        self.holder.get().is_some()
    }
}
pub struct Guard<'a, T: ?Sized> {
    m: &'a Mutex<T>,
}
impl<T: ?Sized> Deref for Guard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        unsafe { &*self.m.data.get() }
    }
}
impl<T: ?Sized> DerefMut for Guard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.m.data.get() }
    }
}
impl<T: ?Sized> Drop for Guard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.m.holder.set(None);
        *HELD.get() -= 1;
    }
}

/// A plain global variable for state that is set up once or only touched in
/// short, non-nested stretches.
pub struct Global<T>(UnsafeCell<T>);
unsafe impl<T> Sync for Global<T> {}
impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Global(UnsafeCell::new(v))
    }
    #[allow(clippy::mut_from_ref)]
    #[inline]
    pub fn get(&self) -> &mut T {
        unsafe { &mut *self.0.get() }
    }
}

/// A small value in a shared object, read and written whole.
pub struct Var<T: Copy>(Cell<T>);
unsafe impl<T: Copy> Sync for Var<T> {}
unsafe impl<T: Copy> Send for Var<T> {}
impl<T: Copy> Var<T> {
    pub const fn new(v: T) -> Self {
        Var(Cell::new(v))
    }
    #[inline]
    pub fn get(&self) -> T {
        self.0.get()
    }
    #[inline]
    pub fn set(&self, v: T) {
        self.0.set(v)
    }
    #[inline]
    pub fn replace(&self, v: T) -> T {
        self.0.replace(v)
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Mutex::new(T::default())
    }
}
