//! A window of a stream of bytes, kept in pages: filled at any place, taken
//! away from the front. Pages exist only where something was written.
use crate::cell::MOST;
use crate::errno::*;
use crate::mm::frame::Frame;
use crate::mm::user::Buf;
use crate::mm::PAGE;
use crate::sync::Global;
use alloc::collections::VecDeque;

/// Memory in all of them together, by cell.
static KEPT: Global<[usize; MOST]> = Global::new([0; MOST]);
pub fn kept(cell: u16) -> usize {
    KEPT.get()[cell as usize]
}
pub struct Bytes {
    pages: VecDeque<Option<Frame>>,
    skip: usize, // of the first page
    cell: u16,
}
impl Bytes {
    pub const fn new(cell: u16) -> Bytes {
        Bytes { pages: VecDeque::new(), skip: 0, cell }
    }
    /// The page for place `at`, and where in it that is.
    fn page(&mut self, at: usize) -> Option<(&Frame, usize)> {
        let at = at + self.skip;
        while self.pages.len() <= at / PAGE {
            self.pages.push_back(None);
        }
        let p = &mut self.pages[at / PAGE];
        if p.is_none() {
            *p = Some(Frame::new()?);
            KEPT.get()[self.cell as usize] += PAGE;
        }
        p.as_ref().map(|f| (f, at % PAGE))
    }
    /// Writes at a place. False if there is no memory.
    pub fn put(&mut self, at: usize, data: &[u8]) -> bool {
        let mut done = 0;
        while done < data.len() {
            let Some((f, o)) = self.page(at + done) else { return false };
            let n = (PAGE - o).min(data.len() - done);
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), f.ptr().add(o), n) };
            done += n;
        }
        true
    }
    /// The same with up to `n` bytes a program gives.
    pub fn fill(&mut self, at: usize, b: &mut Buf, n: usize) -> Res<usize> {
        let mut done = 0;
        while done < n && b.left() > 0 {
            let Some((f, o)) = self.page(at + done) else { return if done > 0 { Ok(done) } else { Err(ENOMEM) } };
            let want = (PAGE - o).min(n - done);
            match b.take(unsafe { core::slice::from_raw_parts_mut(f.ptr().add(o), want) }) {
                Ok(k) => {
                    done += k;
                    if k < want {
                        break;
                    }
                }
                Err(_) if done > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }
    /// What is at a place. Nothing was written there: zeros.
    pub fn get(&self, at: usize, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let a = at + self.skip + done;
            let n = (PAGE - a % PAGE).min(out.len() - done);
            match self.pages.get(a / PAGE) {
                Some(Some(f)) => unsafe { core::ptr::copy_nonoverlapping(f.ptr().add(a % PAGE), out[done..].as_mut_ptr(), n) },
                _ => out[done..done + n].fill(0),
            }
            done += n;
        }
    }
    /// Copies up to `n` bytes from the place `at` to a program.
    pub fn drain(&self, at: usize, b: &mut Buf, n: usize) -> Res<usize> {
        let mut done = 0;
        while done < n && b.left() > 0 {
            let a = at + self.skip + done;
            let want = (PAGE - a % PAGE).min(n - done).min(b.left());
            let Some(Some(f)) = self.pages.get(a / PAGE) else { break };
            match b.put(unsafe { core::slice::from_raw_parts(f.ptr().add(a % PAGE), want) }) {
                Ok(k) => {
                    done += k;
                    if k < want {
                        break;
                    }
                }
                Err(_) if done > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }
    /// The first `n` bytes are done with.
    pub fn advance(&mut self, n: usize) {
        self.skip += n;
        while self.skip >= PAGE {
            if self.pages.pop_front().flatten().is_some() {
                KEPT.get()[self.cell as usize] -= PAGE;
            }
            self.skip -= PAGE;
        }
        if self.pages.is_empty() {
            self.skip = 0;
        }
    }
    pub fn clear(&mut self) {
        *self = Bytes::new(self.cell);
    }
}
impl Drop for Bytes {
    fn drop(&mut self) {
        KEPT.get()[self.cell as usize] -= PAGE * self.pages.iter().flatten().count();
    }
}
