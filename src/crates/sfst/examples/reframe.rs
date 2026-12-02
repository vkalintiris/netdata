//! Rewrite SFST files with their large high-card dictionaries framed in
//! blocks and indexed (`HF{i}` as independent zstd frames, plus `HX{i}`),
//! a large primary chunk framed by field and indexed (`PRIM` as
//! independent zstd frames, plus `PRIX`) and the timestamps of a file of
//! more than one block framed in blocks and indexed (`TIMS` as independent
//! zstd frames, plus `TIMX`; `src/crates/sfst/FORMAT.md`), every other
//! chunk copied byte for byte. With `--multi-valued`, also
//! adds the list of multi-valued fields (`MVAL`) that logs indexing
//! writes. A development tool: it converts existing test data without the
//! WAL files it came from.
//!
//! ```text
//! cargo run -p sfst --features test-util --example reframe -- [--multi-valued] IN OUT
//! cargo run -p sfst --features test-util --example reframe -- --block-bytes 16384 --sizes-only IN...
//! ```
//!
//! With one input file and an output path, writes the output. With
//! `--sizes-only`, writes nothing and prints, per input file, its size and
//! the size it would have reframed (`--block-bytes` and `--group-bytes`
//! set the block and group sizes, by default the writer's). A chunk already
//! framed is framed again from its decoded bytes, and an existing `HX{i}`,
//! `PRIX`, `TIMX` or `MVAL` is replaced.

use std::path::PathBuf;

use chunk_file::container::{Container, HEADER_SIZE, StreamingWriter};
use clap::Parser;

#[derive(Parser)]
#[command(
    name = "reframe",
    about = "Frame and index the large dictionaries and primary chunks of SFST files"
)]
struct Cli {
    /// Key bytes per block.
    #[arg(long, default_value_t = sfst::BLOCK_KEY_BYTES)]
    block_bytes: usize,
    /// Serialized value bytes per group of the primary chunk.
    #[arg(long, default_value_t = sfst::GROUP_VALUE_BYTES)]
    group_bytes: usize,
    /// Print the sizes before and after instead of writing a file.
    #[arg(long)]
    sizes_only: bool,
    /// Add the list of multi-valued fields (`MVAL`), as logs indexing does.
    #[arg(long)]
    multi_valued: bool,
    /// The input file, then the output path; with `--sizes-only`, input
    /// files only.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
}

/// The id of `HF{i}`'s index chunk (`HX` and the same index bytes).
fn index_id(id: [u8; 4]) -> Option<[u8; 4]> {
    (id[..2] == *b"HF").then_some([b'H', b'X', id[2], id[3]])
}

/// A file's chunks, in order, as id and payload.
type Chunks = Vec<([u8; 4], Vec<u8>)>;

/// The input file rewritten: (its chunks, in order, as id and payload).
fn reframe(
    data: &[u8],
    block_bytes: usize,
    group_bytes: usize,
    multi_valued: bool,
) -> Result<Chunks, Box<dyn std::error::Error>> {
    let magic: [u8; 4] = data[..4].try_into()?;
    let version = u32::from_le_bytes(data[4..8].try_into()?);
    let num_chunks = u32::from_le_bytes(data[8..12].try_into()?);
    let container = Container::open(data, &magic, version)?;
    let toc = chunk_file::Toc::parse(data, HEADER_SIZE, num_chunks)?;
    let mut out = Vec::new();
    let mut multi_valued = match multi_valued {
        true => Some(sfst::multi_valued_chunk(data)?),
        false => None,
    };
    for meta in toc.iter() {
        if meta.id[..2] == *b"HX" || [*b"PRIX", *b"TIMX", *b"MVAL"].contains(&meta.id) {
            // Rebuilt from its chunk below, or from the rows.
            continue;
        }
        // The multi-valued fields precede the mid-card, high-card and
        // stream-batch chunks.
        if [*b"MF", *b"HF", *b"SB"].contains(&[meta.id[0], meta.id[1]])
            && let Some(payload) = multi_valued.take()
        {
            out.push((*b"MVAL", payload));
        }
        let payload = container.chunk(meta.id)?;
        if meta.id == *b"TIMS" {
            match sfst::reframe_timestamps(payload, sfst::TIME_BLOCK_ROWS)? {
                Some((framed, index)) => {
                    if zstd::decode_all(&framed[..])? != zstd::decode_all(payload)? {
                        return Err("reframed timestamps decode to other bytes".into());
                    }
                    // The index precedes TIMS, as PRIX precedes PRIM.
                    out.push((*b"TIMX", index));
                    out.push((meta.id, framed));
                }
                None => out.push((meta.id, payload.to_vec())),
            }
            continue;
        }
        if meta.id == *b"PRIM" {
            match sfst::reframe_primary(payload, group_bytes)? {
                Some((framed, index)) => {
                    if zstd::decode_all(&framed[..])? != zstd::decode_all(payload)? {
                        return Err("a reframed primary chunk decodes to other bytes".into());
                    }
                    // The index precedes PRIM, which closes the hot prefix.
                    out.push((*b"PRIX", index));
                    out.push((meta.id, framed));
                }
                None => out.push((meta.id, payload.to_vec())),
            }
            continue;
        }
        match index_id(meta.id) {
            Some(hx) => match sfst::reframe_high_field(payload, block_bytes)? {
                Some((framed, index)) => {
                    // Old readers decode the whole payload: it must stay the
                    // same bytes.
                    if zstd::decode_all(&framed[..])? != zstd::decode_all(payload)? {
                        return Err("a reframed dictionary decodes to other bytes".into());
                    }
                    out.push((meta.id, framed));
                    out.push((hx, index));
                }
                None => out.push((meta.id, payload.to_vec())),
            },
            None => out.push((meta.id, payload.to_vec())),
        }
    }
    Ok(out)
}

/// Bytes of a container holding `chunks`: header, TOC with its end entry,
/// and each payload with its CRC.
fn container_size(chunks: &[([u8; 4], Vec<u8>)]) -> usize {
    HEADER_SIZE + 12 * (chunks.len() + 1) + chunks.iter().map(|(_, p)| p.len() + 4).sum::<usize>()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    if cli.sizes_only {
        for path in &cli.paths {
            let data = std::fs::read(path)?;
            let chunks = reframe(&data, cli.block_bytes, cli.group_bytes, cli.multi_valued)?;
            println!(
                "{}\t{}\t{}",
                path.display(),
                data.len(),
                container_size(&chunks)
            );
        }
        return Ok(());
    }
    let [input, output] = cli.paths.as_slice() else {
        return Err("expected an input file and an output path".into());
    };
    let data = std::fs::read(input)?;
    let chunks = reframe(&data, cli.block_bytes, cli.group_bytes, cli.multi_valued)?;
    let magic: [u8; 4] = data[..4].try_into()?;
    let version = u32::from_le_bytes(data[4..8].try_into()?);
    let tmp = output.with_extension("reframe-tmp");
    let file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    let mut writer = StreamingWriter::new(file, magic, version, chunks.len() as u32)?;
    for (id, payload) in &chunks {
        writer.write_chunk(*id, payload)?;
    }
    let file = writer.finish()?;
    file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    std::fs::rename(&tmp, output)?;

    // The output must open as a query reader does.
    sfst::IndexReader::open(&std::fs::read(output)?)?;
    Ok(())
}
