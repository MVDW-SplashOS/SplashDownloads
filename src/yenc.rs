//! yEnc, how binaries are posted to Usenet: each byte + 42, with a few
//! escaped (`=` then the byte + 64), between `=ybegin`/`=ypart` and `=yend`
//! lines that give the name, the part's place in the file and its CRC32.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    /// the whole file's size
    pub size: u64,
    /// where this part goes in the file (0-based)
    pub offset: u64,
    pub data: Vec<u8>,
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    // name= is last and may hold spaces
    if key == "name" {
        return line.find(" name=").map(|i| line[i + 6..].trim_end());
    }
    line.split_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

/// Decode an article's body (lines without their CRLF, already
/// un-dot-stuffed). The CRC32 is checked when the article gives one.
pub fn decode(lines: &[Vec<u8>]) -> Result<Part, String> {
    let mut it = lines.iter().skip_while(|l| !l.starts_with(b"=ybegin "));
    let begin = String::from_utf8_lossy(it.next().ok_or("Not yEnc: no =ybegin line")?).into_owned();
    let size: u64 = field(&begin, "size")
        .and_then(|s| s.parse().ok())
        .ok_or("=ybegin without a size")?;
    let name = field(&begin, "name").unwrap_or("").to_string();
    let multipart = field(&begin, "part").is_some();
    let mut offset = 0;
    let mut data = Vec::new();
    let mut end = None;
    let mut first = true;
    for line in it {
        if first && multipart && line.starts_with(b"=ypart ") {
            let p = String::from_utf8_lossy(line).into_owned();
            let b: u64 = field(&p, "begin")
                .and_then(|s| s.parse().ok())
                .ok_or("=ypart without a begin")?;
            offset = b.saturating_sub(1);
            first = false;
            continue;
        }
        first = false;
        if line.starts_with(b"=yend") {
            end = Some(String::from_utf8_lossy(line).into_owned());
            break;
        }
        let mut escaped = false;
        for &c in line {
            if escaped {
                data.push(c.wrapping_sub(64).wrapping_sub(42));
                escaped = false;
            } else if c == b'=' {
                escaped = true;
            } else {
                data.push(c.wrapping_sub(42));
            }
        }
    }
    let end = end.ok_or("The article is cut off: no =yend line")?;
    if let Some(n) = field(&end, "size").and_then(|s| s.parse::<usize>().ok()) {
        if n != data.len() {
            return Err(format!(
                "The article is damaged: {} of {n} bytes",
                data.len()
            ));
        }
    }
    let crc = if multipart {
        field(&end, "pcrc32")
    } else {
        field(&end, "crc32").or_else(|| field(&end, "pcrc32"))
    };
    if let Some(want) = crc.and_then(|c| u32::from_str_radix(c, 16).ok()) {
        if crc32fast::hash(&data) != want {
            return Err("The article is damaged: its checksum does not match".into());
        }
    }
    if offset + data.len() as u64 > size {
        return Err("The article does not fit in its file".into());
    }
    Ok(Part {
        name,
        size,
        offset,
        data,
    })
}

/// Encode `data` as one yEnc part of a file (tests, and the test server).
pub fn encode(name: &str, size: u64, part: Option<(u32, u32, u64)>, data: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    match part {
        Some((n, total, offset)) => {
            lines.push(
                format!("=ybegin part={n} total={total} line=128 size={size} name={name}")
                    .into_bytes(),
            );
            lines.push(
                format!(
                    "=ypart begin={} end={}",
                    offset + 1,
                    offset + data.len() as u64
                )
                .into_bytes(),
            );
        }
        None => lines.push(format!("=ybegin line=128 size={size} name={name}").into_bytes()),
    }
    let mut line = Vec::new();
    for (i, &b) in data.iter().enumerate() {
        let c = b.wrapping_add(42);
        let first_or_last = line.is_empty() || i + 1 == data.len();
        let escape = matches!(c, 0 | b'\n' | b'\r' | b'=')
            || (first_or_last && matches!(c, b' ' | b'\t' | b'.'));
        if escape {
            line.push(b'=');
            line.push(c.wrapping_add(64));
        } else {
            line.push(c);
        }
        if line.len() >= 128 {
            lines.push(std::mem::take(&mut line));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    let crc = crc32fast::hash(data);
    lines.push(
        match part {
            Some((n, _, _)) => format!("=yend size={} part={n} pcrc32={crc:08x}", data.len()),
            None => format!("=yend size={} crc32={crc:08x}", data.len()),
        }
        .into_bytes(),
    );
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways() {
        let data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        let whole = decode(&encode("all bytes.bin", 5000, None, &data)).unwrap();
        assert_eq!(
            (whole.name.as_str(), whole.size, whole.offset),
            ("all bytes.bin", 5000, 0)
        );
        assert_eq!(whole.data, data);

        let part = decode(&encode("f.rar", 9000, Some((2, 3, 3000)), &data[..3000])).unwrap();
        assert_eq!((part.offset, part.data.len()), (3000, 3000));
        assert_eq!(part.data, data[..3000]);

        let mut lines = encode("f", 5000, None, &data);
        lines[3][5] ^= 1;
        assert!(decode(&lines).unwrap_err().contains("damaged"));
        let mut cut = encode("f", 5000, None, &data);
        cut.pop();
        assert!(decode(&cut).unwrap_err().contains("cut off"));
        assert!(decode(&[b"hello".to_vec()]).is_err());
    }
}
