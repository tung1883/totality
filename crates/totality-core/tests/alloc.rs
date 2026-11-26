//! Blocks freed in a transaction still belong to the volume on the disk until the commit: file data, which is
//! written straight to the device, must not land on them. Runs without a disk image.
use totality_core::device::BlockDevice;
use totality_core::rd;
use totality_core::space::Space;
use totality_core::tx::Tx;
use totality_core::Result;
use std::collections::{HashMap, HashSet};

const BS: usize = 4096;

struct Mem(HashMap<u64, Vec<u8>>);

impl BlockDevice for Mem {
    fn block_size(&self) -> u32 {
        BS as u32
    }
    fn set_block_size(&mut self, _: u32) {}
    fn len_blocks(&self) -> u64 {
        64
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        match self.0.get(&bno) {
            Some(b) => buf.copy_from_slice(b),
            None => buf.fill(0),
        }
        Ok(())
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        self.0.insert(bno, buf.to_vec());
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// One chunk of 64 blocks, its bitmap in block 1; blocks `0..used` are allocated.
fn space(used: u64) -> (Space, Tx<Mem>) {
    let mut bitmap = vec![0u8; BS];
    for b in 0..used {
        bitmap[(b / 8) as usize] |= 1 << (b % 8);
    }
    let mut cib = vec![0u8; BS];
    rd::put_u64(&mut cib, 40 + 16, 64); // block count (low half of the word)
    rd::put_u64(&mut cib, 40 + 20, 64 - used); // free count
    rd::put_u64(&mut cib, 40 + 24, 1); // bitmap block
    let tx = Tx::new(Mem(HashMap::from([(1, bitmap)])), "unused.undo");
    let space = Space {
        bs: BS,
        sm_bno: 2,
        sm_blocks: 1,
        sm: vec![0u8; BS],
        blocks_per_chunk: 64,
        chunks_per_cib: 1,
        block_count: 64,
        chunk_count: 1,
        cib_count: 1,
        cab_count: 0,
        free_count: 64 - used,
        addr_offset: 0,
        cibs: vec![(3, cib)],
        chunks: vec![(0, 0)],
        bitmaps: HashMap::new(),
        dirty_cibs: HashSet::new(),
        held: Vec::new(),
        hint: 0,
        xid: 1,
    };
    (space, tx)
}

#[test]
fn file_data_avoids_blocks_freed_before_the_commit() {
    let (mut s, mut tx) = space(8);
    s.free_run(&mut tx, 2, 4).unwrap(); // an old file at 2..6 is deleted
    assert_eq!(s.alloc_data_run(&mut tx, 3).unwrap(), (8, 3), "not on the old file");
    assert_eq!(s.alloc_run(&mut tx, 1).unwrap(), (2, 1), "buffered metadata may reuse it");
    s.held.clear(); // committed
    assert_eq!(s.alloc_data_run(&mut tx, 8).unwrap(), (3, 3));
}

#[test]
fn a_data_run_stops_before_a_held_block() {
    let (mut s, mut tx) = space(8);
    s.free_run(&mut tx, 6, 1).unwrap();
    s.free_run(&mut tx, 2, 2).unwrap();
    // 2, 3 and 6 are held, 8.. is free
    assert_eq!(s.alloc_data_run(&mut tx, 10).unwrap(), (8, 10));
}

#[test]
fn no_space_rather_than_overwriting() {
    let (mut s, mut tx) = space(64);
    s.free_run(&mut tx, 10, 5).unwrap();
    assert!(s.alloc_data_run(&mut tx, 1).is_err());
}
