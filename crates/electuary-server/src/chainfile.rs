//! The server's chain on disk: every block's header and filter, so a restart only fetches the
//! blocks it missed.
//!
//! The file is a header line and the network's genesis hash, then one record per height:
//! `header[85] || varint(len) || filter`. Records are only appended, or cut off after a reorg.
//! A record cut short by a crash is dropped on the next start.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use electuary_xsl::codec::{write_varint, Reader};
use electuary_xsl::params::Network;
use electuary_xsl::types::BlockHeader;

const MAGIC: &[u8] = b"electuary-chain-v1\n";

/// A block's header and filter, as saved.
pub type SavedBlock = (BlockHeader, Vec<u8>);

/// An open chain file.
pub struct ChainFile {
    file: File,
    /// Where each height's record starts; the last entry is the end of the file.
    offsets: Vec<u64>,
}

impl ChainFile {
    /// Open or create the file, returning it with the blocks it holds.
    pub fn open(path: &Path, network: Network) -> Result<(Self, Vec<SavedBlock>), String> {
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(err)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(err)?;

        let mut prefix = MAGIC.to_vec();
        prefix.extend_from_slice(&network.genesis_hash());
        if data.is_empty() {
            file.write_all(&prefix).map_err(err)?;
            file.sync_data().map_err(err)?;
            let offsets = vec![prefix.len() as u64];
            return Ok((Self { file, offsets }, Vec::new()));
        }
        if !data.starts_with(&prefix) {
            return Err(format!(
                "{} isn't a {} chain file; move it away or pick another --data-dir",
                path.display(),
                network.name()
            ));
        }

        let mut blocks = Vec::new();
        let mut offsets = vec![prefix.len() as u64];
        let mut pos = prefix.len();
        while pos < data.len() {
            let mut r = Reader::new(&data[pos..]);
            let record = (|| {
                let header = BlockHeader::from_bytes(r.bytes(BlockHeader::LEN)?)?;
                let len = r.varint_max(r.remaining() as u64)? as usize;
                Ok::<_, electuary_xsl::codec::DecodeError>((header, r.bytes(len)?.to_vec()))
            })();
            let Ok(record) = record else { break };
            pos = data.len() - r.remaining();
            blocks.push(record);
            offsets.push(pos as u64);
        }
        let mut chain = Self { file, offsets };
        if pos < data.len() {
            eprintln!(
                "dropping a damaged record at block {} in {}",
                blocks.len(),
                path.display()
            );
            chain.truncate(blocks.len() as u64).map_err(err)?;
        }
        Ok((chain, blocks))
    }

    /// Blocks in the file.
    pub fn len(&self) -> u64 {
        self.offsets.len() as u64 - 1
    }

    /// Drop the blocks from `height` up.
    pub fn truncate(&mut self, height: u64) -> std::io::Result<()> {
        if height >= self.len() {
            return Ok(());
        }
        self.offsets.truncate(height as usize + 1);
        let end = *self.offsets.last().expect("header offset");
        self.file.set_len(end)?;
        self.file.sync_data()
    }

    /// Write the block at `height`, replacing it and anything after it if they're there.
    pub fn put(&mut self, height: u64, header: &BlockHeader, filter: &[u8]) -> std::io::Result<()> {
        if height > self.len() {
            return Err(std::io::Error::other(format!(
                "block {height} would leave a gap after {}",
                self.len()
            )));
        }
        self.truncate(height)?;
        let mut record = header.to_bytes().to_vec();
        write_varint(&mut record, filter.len() as u64);
        record.extend_from_slice(filter);
        let end = *self.offsets.last().expect("header offset");
        self.file.seek(SeekFrom::Start(end))?;
        self.file.write_all(&record)?;
        self.offsets.push(end + record.len() as u64);
        Ok(())
    }

    /// Flush written blocks to disk.
    pub fn flush(&mut self) -> std::io::Result<()> {
        self.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_reopening_reorgs_and_torn_writes() {
        let dir = std::env::temp_dir().join(format!("electuary-chainfile-{}", std::process::id()));
        let path = dir.join("chain.dat");
        let _ = std::fs::remove_file(&path);
        let net = Network::Devnet;
        let header = net.genesis_block().header;

        let (mut f, blocks) = ChainFile::open(&path, net).unwrap();
        assert!(blocks.is_empty());
        for h in 0..5u64 {
            f.put(h, &header, &vec![h as u8; h as usize]).unwrap();
        }
        f.put(3, &header, b"new").unwrap();
        f.flush().unwrap();
        drop(f);

        let (f, blocks) = ChainFile::open(&path, net).unwrap();
        assert_eq!(f.len(), 4);
        assert_eq!(blocks[3].1, b"new");
        assert_eq!(blocks[2].1, vec![2u8; 2]);
        drop(f);

        // Half a record at the end, as after a crash, is dropped.
        let mut raw = OpenOptions::new().append(true).open(&path).unwrap();
        raw.write_all(&header.to_bytes()[..40]).unwrap();
        drop(raw);
        let (mut f, blocks) = ChainFile::open(&path, net).unwrap();
        assert_eq!(blocks.len(), 4);
        f.put(4, &header, b"x").unwrap();
        drop(f);
        assert_eq!(ChainFile::open(&path, net).unwrap().1.len(), 5);

        assert!(ChainFile::open(&path, Network::Mainnet).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
