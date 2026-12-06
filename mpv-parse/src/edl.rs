#[derive(Debug, Clone, PartialEq)]
pub struct EdlRecord {
    pub is_header: bool,
    pub params: Vec<(String, String)>,
}

/// Safe parser for mpv EDL v0 syntax with no static parameter limit and checked
/// `%len%` length-prefixed blobs.
pub fn parse_edl_records(mut input: &[u8]) -> Result<Vec<EdlRecord>, String> {
    let mut records = Vec::new();
    while !input.is_empty() {
        if input[0] == b'#' {
            if let Some(pos) = input.iter().position(|&b| b == b'\n') {
                input = &input[pos + 1..];
            } else {
                input = &[];
            }
            continue;
        }
        if input[0] == b'\n' || input[0] == b';' {
            input = &input[1..];
            continue;
        }
        let is_header = if input[0] == b'!' {
            input = &input[1..];
            true
        } else {
            false
        };

        let mut params = Vec::new();
        let mut nparam = 0usize;
        loop {
            let eq_or_stop = input
                .iter()
                .position(|&b| matches!(b, b'=' | b'%' | b',' | b';' | b'\n'))
                .unwrap_or(input.len());

            let name = if eq_or_stop > 0
                && eq_or_stop < input.len()
                && input[eq_or_stop] == b'='
            {
                let n = String::from_utf8_lossy(&input[..eq_or_stop]).into_owned();
                input = &input[eq_or_stop + 1..];
                n
            } else if is_header {
                if nparam == 0 {
                    "type".to_string()
                } else {
                    "-".to_string()
                }
            } else {
                match nparam {
                    0 => "file".to_string(),
                    1 => "start".to_string(),
                    2 => "length".to_string(),
                    _ => "-".to_string(),
                }
            };

            let val = if input.first() == Some(&b'%') {
                input = &input[1..];
                let end_num = input
                    .iter()
                    .position(|&b| !b.is_ascii_digit())
                    .unwrap_or(input.len());
                if end_num == 0 || input.get(end_num) != Some(&b'%') {
                    return Err("Invalid EDL %len% length specifier".to_string());
                }
                let num_str = std::str::from_utf8(&input[..end_num]).map_err(|_| "UTF-8 error")?;
                let len: usize = num_str
                    .parse()
                    .map_err(|_| "EDL %len% overflow".to_string())?;
                input = &input[end_num + 1..];
                if len > input.len() {
                    return Err("EDL %len% truncated".to_string());
                }
                let v = String::from_utf8_lossy(&input[..len]).into_owned();
                input = &input[len..];
                v
            } else {
                let val_end = input
                    .iter()
                    .position(|&b| matches!(b, b',' | b';' | b'\n'))
                    .unwrap_or(input.len());
                let v = String::from_utf8_lossy(&input[..val_end]).into_owned();
                input = &input[val_end..];
                v
            };

            params.push((name, val));
            nparam += 1;

            if input.first() == Some(&b',') {
                input = &input[1..];
            } else {
                break;
            }
        }
        records.push(EdlRecord { is_header, params });
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edl_many_params_and_percent_string() {
        let mut s = String::from("!global_tags");
        for i in 0..35 {
            s.push_str(&format!(",k{i}=v{i}"));
        }
        s.push_str("\n%5%a,b;c,0,10\n");
        let recs = parse_edl_records(s.as_bytes()).unwrap();
        assert_eq!(recs.len(), 2);
        assert!(recs[0].is_header);
        assert_eq!(recs[0].params.len(), 36);
        assert!(!recs[1].is_header);
        assert_eq!(recs[1].params[0], ("file".into(), "a,b;c".into()));
    }
}
