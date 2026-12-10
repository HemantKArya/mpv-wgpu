pub mod cookie;
pub mod ebml;
pub mod edl;
pub mod json;
pub mod playlist;
pub mod regex_safe;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_vint_decoding() {
        // 1-byte VINT: 0x82 -> value 2, len 1
        assert_eq!(ebml::read_vint(&[0x82]).unwrap(), (2, 1));
        // 2-byte VINT: 0x40, 0x7F -> value 127, len 2
        assert_eq!(ebml::read_vint(&[0x40, 0x7F]).unwrap(), (127, 2));
        assert_eq!(ebml::read_vint(&[0x00]), Err(ebml::EbmlError::InvalidVint));
    }

    #[test]
    fn edl_percent_framed_parsing() {
        let doc = "# mpv EDL v0\n%18%https://a.tv/x,y=1,10.5,30.0\n";
        let segs = edl::parse_edl(doc).unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].uri, "https://a.tv/x,y=1");
        assert_eq!(segs[0].start, Some(10.5));
        assert_eq!(segs[0].length, Some(30.0));
    }

    #[test]
    fn json_depth_guard() {
        assert!(json::parse_bounded_json(r#"{"a":{"b":1}}"#, 4).is_ok());
        assert!(json::parse_bounded_json("[[[[1]]]]", 2).is_err());
    }
}
