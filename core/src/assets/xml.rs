//! XML well-formedness checks for edited CEGUI documents.

/// A parse problem with its 1-based line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlProblem {
    pub message: String,
    pub line: usize,
}

/// `None` when `text` is well-formed XML.
pub fn check(text: &str) -> Option<XmlProblem> {
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    match roxmltree::Document::parse_with_options(text, opts) {
        Ok(_) => None,
        Err(e) => {
            let pos = e.pos();
            Some(XmlProblem { message: format!("{e}"), line: pos.row as usize })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_line() {
        assert!(check("<a><b/></a>").is_none());
        let p = check("<a>\n<b>\n</a>").unwrap();
        assert_eq!(p.line, 3);
    }
}
