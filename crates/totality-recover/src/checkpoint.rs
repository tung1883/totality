//! A scan of a big disk can take most of an hour. This saves what a scan has found so far, now and then and when it is stopped,
//! so the next run goes on from there instead of from the start. Text format, written to a temporary file and renamed, so a
//! crash while saving never leaves a torn checkpoint.
use crate::save::{esc, unesc};
use std::io::{self, BufRead, Write};
use std::path::Path;

/// The pieces of a checkpoint the APFS scan keeps: tree nodes and the position the scan had reached.
pub(crate) struct Saved<N> {
    pub position: u64,
    pub total: u64,
    pub block_size: u64,
    pub nodes: Vec<N>,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// One node as lines: the node line, then its records.
pub(crate) trait Line: Sized {
    fn write(&self, w: &mut dyn Write) -> io::Result<()>;
    /// `None` for a line that does not belong to this node type
    fn read_node(fields: &[&str]) -> io::Result<Self>;
    fn read_record(&mut self, fields: &[&str]) -> io::Result<()>;
}

pub(crate) fn save<N: Line>(path: &Path, position: u64, total: u64, block_size: u64, nodes: &[N]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
        writeln!(w, "TOTALITY-CHECKPOINT 1")?;
        writeln!(w, "P\t{position}\t{total}\t{block_size}")?;
        for n in nodes {
            n.write(&mut w)?;
        }
        w.flush()?;
    }
    std::fs::rename(&tmp, path)
}

pub(crate) fn load<N: Line>(path: &Path) -> io::Result<Saved<N>> {
    let mut lines = io::BufReader::new(std::fs::File::open(path)?).lines();
    if lines.next().transpose()?.as_deref() != Some("TOTALITY-CHECKPOINT 1") {
        return Err(bad("not a checkpoint of this program"));
    }
    let head = lines.next().transpose()?.ok_or_else(|| bad("empty checkpoint"))?;
    let h: Vec<&str> = head.split('\t').collect();
    if h.len() != 4 || h[0] != "P" {
        return Err(bad("bad checkpoint header"));
    }
    let num = |s: &str| s.parse::<u64>().map_err(|_| bad("bad number in the checkpoint"));
    let mut saved = Saved { position: num(h[1])?, total: num(h[2])?, block_size: num(h[3])?, nodes: Vec::new() };
    for line in lines {
        let line = line?;
        let f: Vec<&str> = line.split('\t').collect();
        match f.first().copied() {
            Some("N") => saved.nodes.push(N::read_node(&f)?),
            Some("R") => saved.nodes.last_mut().ok_or_else(|| bad("a record before any node"))?.read_record(&f)?,
            Some("") | None => {}
            _ => return Err(bad("unknown line in the checkpoint")),
        }
    }
    Ok(saved)
}

pub(crate) fn text(s: &str) -> String {
    esc(s)
}
pub(crate) fn untext(s: &str) -> String {
    unesc(s)
}
