//! In-process qcow2 growth, with `qemu-img resize` as a fallback.
//!
//! Only images without backing files, snapshots, encryption or external data
//! are handled here. Growing rewrites the header size and, when the virtual
//! size outgrows the existing L1 table, appends a larger L1 table (and marks
//! its cluster allocated in the refcount block) without touching the data
//! clusters.

use std::fs;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use super::open_rw;

const QCOW2_MAGIC: u32 = 0x5146_49fb;
const HEADER_BYTES: usize = 104;
const INCOMPAT_DIRTY: u64 = 1 << 0;
const INCOMPAT_CORRUPT: u64 = 1 << 1;
const INCOMPAT_EXTERNAL_DATA: u64 = 1 << 2;
const INCOMPAT_COMPRESSION_TYPE: u64 = 1 << 3;

/// Typed error so `grow()` only falls back to `qemu-img` for valid qcow2
/// features that the narrow in-process resizer does not handle—never for
/// corrupt, non-qcow2, or I/O errors.
pub(super) enum GrowError {
    Unsupported(anyhow::Error),
    Fatal(anyhow::Error),
}

/// Resize with `qemu-img`, using `binary` when the caller already resolved it.
///
/// `None` resolves `qemu-img` through `PATH` and the common install locations
/// via the shared tool resolver. Every candidate is validated as a real file;
/// the resolved path is never a bare name.
pub(super) fn qemu_img_resize(path: &Path, target: u64, binary: Option<&Path>) -> Result<bool> {
    let resolved;
    let binary = match binary {
        Some(binary) => binary,
        None => {
            resolved = crate::config::resolve_qemu_img().context(
                "qemu-img is not installed on PATH or in /usr/bin, /usr/local/bin, or /usr/sbin",
            )?;
            &resolved
        }
    };
    let output = Command::new(binary)
        .args(["resize", "-f", "qcow2", "--"])
        .arg(path)
        .arg(target.to_string())
        .output()
        .context("failed to execute qemu-img")?;
    if !output.status.success() {
        bail!(
            "qemu-img resize failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy)]
struct Header {
    cluster_bits: u32,
    size: u64,
    l1_size: u32,
    l1_table_offset: u64,
    refcount_table_offset: u64,
    refcount_table_clusters: u32,
    nb_snapshots: u32,
    incompatible_features: u64,
    refcount_order: u32,
    backing_file_offset: u64,
    crypt_method: u32,
}

fn be_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

fn be_u64(buf: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ])
}

fn read_header(file: &fs::File) -> Result<Header> {
    let mut buf = [0u8; HEADER_BYTES];
    file.read_exact_at(&mut buf[..72], 0)
        .context("not a qcow2 image (truncated header)")?;
    let magic = be_u32(&buf, 0);
    if magic != QCOW2_MAGIC {
        bail!("not a qcow2 image (magic 0x{magic:08x})");
    }
    let version = be_u32(&buf, 4);
    if !matches!(version, 2 | 3) {
        bail!("unsupported qcow2 version {version}");
    }
    if version >= 3 {
        file.read_exact_at(&mut buf[72..HEADER_BYTES], 72)
            .context("truncated qcow2 v3 header")?;
    }
    let header_length = if version >= 3 { be_u32(&buf, 100) } else { 72 };
    if !(72..=(1 << 20)).contains(&header_length) {
        bail!("unsupported qcow2 header length {header_length}");
    }
    let refcount_order = if version >= 3 { be_u32(&buf, 96) } else { 4 };
    let incompatible_features = if version >= 3 { be_u64(&buf, 72) } else { 0 };
    Ok(Header {
        cluster_bits: be_u32(&buf, 20),
        size: be_u64(&buf, 24),
        crypt_method: be_u32(&buf, 32),
        l1_size: be_u32(&buf, 36),
        l1_table_offset: be_u64(&buf, 40),
        refcount_table_offset: be_u64(&buf, 48),
        refcount_table_clusters: be_u32(&buf, 56),
        nb_snapshots: be_u32(&buf, 60),
        incompatible_features,
        refcount_order,
        backing_file_offset: be_u64(&buf, 8),
    })
}

pub(super) fn grow_qcow2(path: &Path, target: u64) -> std::result::Result<bool, GrowError> {
    let file = open_rw(path).map_err(GrowError::Fatal)?;
    let header = read_header(&file).map_err(GrowError::Fatal)?;
    let file_len = file
        .metadata()
        .context("failed to stat qcow2 image")
        .map_err(GrowError::Fatal)?
        .len();
    let incompatible = header.incompatible_features;
    // Cloud Hypervisor leaves the dirty flag set after a VM stops. The image is
    // still writable and boots normally, so only corrupt or unknown features
    // are rejected.
    if incompatible & INCOMPAT_CORRUPT != 0 {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "qcow2 image is corrupt; refusing to resize it"
        )));
    }
    if header.backing_file_offset != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 images with a backing file are not resized in-process"
        )));
    }
    if header.crypt_method != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "encrypted qcow2 images are not resized in-process"
        )));
    }
    if header.nb_snapshots != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 images with internal snapshots are not resized in-process"
        )));
    }
    if incompatible & INCOMPAT_EXTERNAL_DATA != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 images with external data files are not resized in-process"
        )));
    }
    if incompatible & INCOMPAT_COMPRESSION_TYPE != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 images with extended compression metadata are not resized in-process"
        )));
    }
    if incompatible & !INCOMPAT_DIRTY != 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 image uses unsupported incompatible feature bits (0x{incompatible:x})"
        )));
    }
    if !(9..=21).contains(&header.cluster_bits) {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "invalid qcow2 cluster size (2^{})",
            header.cluster_bits
        )));
    }
    let cluster_size = 1u64 << header.cluster_bits;
    if target <= header.size {
        return Ok(false);
    }
    if header.l1_size == 0 || header.l1_size as u64 > (1 << 24) {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "unreasonable qcow2 L1 table size {}",
            header.l1_size
        )));
    }
    let target = target
        .checked_add(cluster_size - 1)
        .map(|size| size & !(cluster_size - 1))
        .context("rootfs size overflow")
        .map_err(GrowError::Fatal)?;
    let l2_entries = cluster_size / 8;
    let l2_coverage = l2_entries
        .checked_mul(cluster_size)
        .context("qcow2 coverage overflow")
        .map_err(GrowError::Fatal)?;
    let new_l1_size = target.div_ceil(l2_coverage);
    if new_l1_size > u32::MAX as u64 {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "requested qcow2 size is too large"
        )));
    }

    if new_l1_size <= header.l1_size as u64 {
        // The existing L1 table already covers the new space; only the header
        // size needs to change.
        file.write_all_at(&target.to_be_bytes(), 24)
            .context("failed to update the qcow2 size")
            .map_err(GrowError::Fatal)?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", path.display()))
            .map_err(GrowError::Fatal)?;
        return Ok(true);
    }

    if new_l1_size.saturating_mul(8) > cluster_size {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "new qcow2 L1 table does not fit in one cluster"
        )));
    }
    if header.l1_table_offset == 0
        || header.l1_table_offset % cluster_size != 0
        || header.refcount_table_offset == 0
        || header.refcount_table_offset % cluster_size != 0
    {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "qcow2 table offsets are zero or unaligned"
        )));
    }
    let (new_l1_cluster, refcount_entry_bytes) =
        allocate_l1_cluster(&file, &header, cluster_size, file_len)?;
    let new_l1_offset = new_l1_cluster
        .checked_mul(cluster_size)
        .context("qcow2 L1 offset overflow")
        .map_err(GrowError::Fatal)?;
    let new_end = new_l1_offset
        .checked_add(cluster_size)
        .context("qcow2 image end overflow")
        .map_err(GrowError::Fatal)?;
    let old_l1_len = (header.l1_size as usize)
        .checked_mul(8)
        .filter(|len| *len <= cluster_size as usize)
        .context("qcow2 old L1 table exceeds one cluster")
        .map_err(GrowError::Fatal)?;
    let old_l1_end = header
        .l1_table_offset
        .checked_add(old_l1_len as u64)
        .context("qcow2 old L1 offset overflow")
        .map_err(GrowError::Fatal)?;
    if old_l1_end > file_len {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "qcow2 old L1 table extends past end of file"
        )));
    }
    let mut old_l1 = vec![0u8; old_l1_len];
    file.read_exact_at(&mut old_l1, header.l1_table_offset)
        .context("failed to read the old qcow2 L1 table")
        .map_err(GrowError::Fatal)?;
    let mut new_table = vec![0u8; cluster_size as usize];
    new_table[..old_l1_len].copy_from_slice(&old_l1);
    file.write_all_at(&new_table, new_l1_offset)
        .context("failed to write the new qcow2 L1 table")
        .map_err(GrowError::Fatal)?;
    if file_len < new_end {
        file.set_len(new_end)
            .context("failed to extend the qcow2 image")
            .map_err(GrowError::Fatal)?;
    }
    write_refcount(
        &file,
        &header,
        cluster_size,
        refcount_entry_bytes,
        new_l1_cluster,
        new_end,
    )
    .map_err(GrowError::Fatal)?;

    // Layout matches the header: size (24), crypt method (32, untouched),
    // L1 size (36), L1 offset (40).
    let mut header_update = [0u8; 24];
    header_update[..8].copy_from_slice(&target.to_be_bytes());
    header_update[12..16].copy_from_slice(&(new_l1_size as u32).to_be_bytes());
    header_update[16..24].copy_from_slice(&new_l1_offset.to_be_bytes());
    file.write_all_at(&header_update, 24)
        .context("failed to update the qcow2 header")
        .map_err(GrowError::Fatal)?;
    file.sync_all()
        .with_context(|| format!("failed to sync {}", path.display()))
        .map_err(GrowError::Fatal)?;
    Ok(true)
}

/// Pick the cluster for the new L1 table and mark it allocated.
///
/// The table is always appended past the current end of the image. Reusing a
/// refcount-zero hole would be cheaper in file size, but a dirty image (Cloud
/// Hypervisor leaves that flag set after shutdown) may have stale refcounts, so
/// appending is the only choice that cannot overwrite existing guest data.
fn allocate_l1_cluster(
    file: &fs::File,
    header: &Header,
    cluster_size: u64,
    file_len: u64,
) -> std::result::Result<(u64, usize), GrowError> {
    let order = header.refcount_order;
    if !(3..=6).contains(&order) {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "unsupported qcow2 refcount order {order}"
        )));
    }
    let entry_bytes = (1usize << order) / 8;
    let entries_per_block = cluster_size / (entry_bytes as u64);
    let table_bytes = (header.refcount_table_clusters as u64)
        .checked_mul(cluster_size)
        .context("qcow2 refcount table size overflow")
        .map_err(GrowError::Fatal)?;
    let table_end = header
        .refcount_table_offset
        .checked_add(table_bytes)
        .context("qcow2 refcount table offset overflow")
        .map_err(GrowError::Fatal)?;
    if table_end > file_len {
        return Err(GrowError::Fatal(anyhow::anyhow!(
            "qcow2 refcount table extends past end of file"
        )));
    }
    let table_entries = table_bytes / (size_of::<u64>() as u64);
    let coverage = table_entries.saturating_mul(entries_per_block);
    let cluster = file_len.div_ceil(cluster_size);
    if cluster >= coverage {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 refcount table is full; cannot append an L1 table"
        )));
    }
    let block_index = cluster / entries_per_block;
    let block_offset = refcount_block_offset(file, header, block_index, cluster_size, file_len)
        .map_err(GrowError::Fatal)?;
    if block_offset == 0 {
        return Err(GrowError::Unsupported(anyhow::anyhow!(
            "qcow2 refcount block is missing for cluster {cluster}"
        )));
    }
    Ok((cluster, entry_bytes))
}

fn refcount_block_offset(
    file: &fs::File,
    header: &Header,
    block_index: u64,
    cluster_size: u64,
    file_len: u64,
) -> Result<u64> {
    let entry_offset = block_index
        .checked_mul(8)
        .and_then(|delta| header.refcount_table_offset.checked_add(delta))
        .context("qcow2 refcount table entry offset overflow")?;
    let entry_end = entry_offset
        .checked_add(8)
        .context("qcow2 refcount table entry end overflow")?;
    if entry_end > file_len {
        bail!("qcow2 refcount table entry extends past end of file");
    }
    let mut buf = [0u8; 8];
    file.read_exact_at(&mut buf, entry_offset)
        .context("failed to read the qcow2 refcount table")?;
    let block_offset = u64::from_be_bytes(buf) & 0x00ff_ffff_ffff_fe00;
    if block_offset != 0 && block_offset % cluster_size != 0 {
        bail!("qcow2 refcount block offset 0x{block_offset:x} is not cluster-aligned");
    }
    Ok(block_offset)
}

fn write_refcount(
    file: &fs::File,
    header: &Header,
    cluster_size: u64,
    entry_bytes: usize,
    cluster: u64,
    file_len: u64,
) -> Result<()> {
    let entries_per_block = cluster_size / (entry_bytes as u64);
    let block_index = cluster / entries_per_block;
    let entry = cluster % entries_per_block;
    let block_offset = refcount_block_offset(file, header, block_index, cluster_size, file_len)?;
    if block_offset == 0 {
        bail!("qcow2 refcount block is missing for cluster {cluster}");
    }
    let entry_offset = entry
        .checked_mul(entry_bytes as u64)
        .and_then(|delta| block_offset.checked_add(delta))
        .context("qcow2 refcount entry offset overflow")?;
    let entry_end = entry_offset
        .checked_add(entry_bytes as u64)
        .context("qcow2 refcount entry end overflow")?;
    if entry_end > file_len {
        bail!("qcow2 refcount block extends past end of file");
    }
    let mut current = [0u8; 8];
    file.read_exact_at(&mut current[..entry_bytes], entry_offset)
        .context("failed to read a qcow2 refcount entry")?;
    if current[..entry_bytes].iter().any(|byte| *byte != 0) {
        bail!("qcow2 cluster {cluster} is already allocated");
    }
    // Refcounts are big-endian like every other qcow2 integer.
    current[..entry_bytes].fill(0);
    current[entry_bytes - 1] = 1;
    file.write_all_at(&current[..entry_bytes], entry_offset)
        .context("failed to update a qcow2 refcount entry")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RootfsFormat;
    use crate::vm::rootfs::grow;
    use std::fs::OpenOptions;
    use std::io::Write;

    const CLUSTER: usize = 512;

    fn write_be_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn write_be_u64(buf: &mut [u8], offset: usize, value: u64) {
        buf[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
    }

    /// Build a tiny valid qcow2 with one data cluster and a refcount table for
    /// 256 clusters.
    fn synthetic_qcow2(path: &Path) -> u64 {
        let mut image = vec![0u8; CLUSTER * 6];
        write_be_u32(&mut image, 0, QCOW2_MAGIC);
        write_be_u32(&mut image, 4, 3);
        write_be_u32(&mut image, 20, 9);
        write_be_u64(&mut image, 24, (CLUSTER * 64) as u64);
        write_be_u32(&mut image, 36, 1);
        write_be_u64(&mut image, 40, (CLUSTER * 3) as u64);
        write_be_u64(&mut image, 48, CLUSTER as u64);
        write_be_u32(&mut image, 56, 1);
        write_be_u32(&mut image, 96, 4);
        write_be_u32(&mut image, 100, 104);
        // Refcount table -> block in cluster 2.
        write_be_u64(&mut image, CLUSTER, (CLUSTER * 2) as u64);
        // Clusters 0..=5 are allocated, every other cluster is free.
        for cluster in 0..6 {
            image[CLUSTER * 2 + cluster * 2 + 1] = 1;
        }
        // L1[0] -> L2 table in cluster 4; L2[0] -> data cluster 5.
        write_be_u64(&mut image, CLUSTER * 3, (CLUSTER * 4) as u64);
        write_be_u64(&mut image, CLUSTER * 4, (CLUSTER * 5) as u64);
        image[CLUSTER * 5..CLUSTER * 6].fill(0x5a);
        let mut file = fs::File::create(path).unwrap();
        file.write_all(&image).unwrap();
        file.sync_all().unwrap();
        (CLUSTER * 64) as u64
    }

    fn read_u64(file: &fs::File, offset: u64) -> u64 {
        let mut buf = [0u8; 8];
        file.read_exact_at(&mut buf, offset).unwrap();
        u64::from_be_bytes(buf)
    }

    fn read_u32(file: &fs::File, offset: u64) -> u32 {
        let mut buf = [0u8; 4];
        file.read_exact_at(&mut buf, offset).unwrap();
        u32::from_be_bytes(buf)
    }

    #[test]
    fn qemu_img_resize_uses_the_resolved_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("invoked");
        let binary = dir.path().join("qemu-img");
        fs::write(&binary, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let disk = dir.path().join("disk.qcow2");
        fs::write(&disk, b"disk").unwrap();

        assert!(qemu_img_resize(&disk, 1024, Some(&binary)).unwrap());
        assert!(marker.is_file(), "the resolved qemu-img was not executed");
    }

    #[test]
    fn qcow2_grows_without_losing_the_first_cluster() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        synthetic_qcow2(&path);
        let target = 1024 * 1024;
        assert!(grow(&path, RootfsFormat::Qcow2, target, u64::MAX).unwrap());

        let file = OpenOptions::new().read(true).open(&path).unwrap();
        assert_eq!(read_u64(&file, 24), target);
        let l1_size = read_u32(&file, 36);
        let l1_offset = read_u64(&file, 40);
        assert_eq!(l1_size, 32);
        assert_eq!(l1_offset, (CLUSTER * 6) as u64);
        // The new L1 cluster is allocated with a big-endian refcount of one.
        let refcount_table = read_u64(&file, CLUSTER as u64);
        let mut refcount = [0u8; 2];
        file.read_exact_at(
            &mut refcount,
            refcount_table + (l1_offset / CLUSTER as u64) * 2,
        )
        .unwrap();
        assert_eq!(u16::from_be_bytes(refcount), 1);
        // The old L1 entry still points at the same L2 table.
        assert_eq!(read_u64(&file, l1_offset), (CLUSTER * 4) as u64);
        // And the data cluster is still readable through the new table.
        let l2_offset = read_u64(&file, l1_offset) & 0x00ff_ffff_ffff_fe00;
        let data_offset = read_u64(&file, l2_offset) & 0x00ff_ffff_ffff_fe00;
        let mut data = [0u8; CLUSTER];
        file.read_exact_at(&mut data, data_offset).unwrap();
        assert!(data.iter().all(|byte| *byte == 0x5a));
    }

    #[test]
    fn qcow2_larger_than_the_floor_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        let size = synthetic_qcow2(&path);
        assert!(!grow(&path, RootfsFormat::Qcow2, size, u64::MAX).unwrap());
    }

    #[test]
    fn non_qcow2_bytes_are_rejected_with_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        fs::write(&path, b"not a disk").unwrap();
        let err = grow(&path, RootfsFormat::Qcow2, 1024 * 1024, u64::MAX).unwrap_err();
        assert!(format!("{err:#}").contains("not a qcow2 image"), "{err:#}");
    }

    #[test]
    fn writing_the_header_after_growth_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        synthetic_qcow2(&path);
        let target = 1024 * 1024;
        grow(&path, RootfsFormat::Qcow2, target, u64::MAX).unwrap();
        let before = fs::metadata(&path).unwrap().len();
        assert!(!grow(&path, RootfsFormat::Qcow2, target, u64::MAX).unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
    }

    #[test]
    fn dirty_images_still_grow() {
        // Cloud Hypervisor leaves the qcow2 dirty flag set after shutdown. That
        // must not stop the first boot from growing the disk.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.qcow2");
        synthetic_qcow2(&path);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.write_all_at(&1u64.to_be_bytes(), 72).unwrap();
        file.sync_all().unwrap();
        let target = 1024 * 1024;
        assert!(grow(&path, RootfsFormat::Qcow2, target, u64::MAX).unwrap());
        let file = OpenOptions::new().read(true).open(&path).unwrap();
        assert_eq!(read_u64(&file, 24), target);
        assert_eq!(read_u32(&file, 36), 32);
    }
}
