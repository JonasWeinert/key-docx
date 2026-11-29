//! Key: typing, Enter and Backspace in real documents lay them out incrementally, exactly as a
//! full layout does. The documents aren't in the repository: point `KEY_DOCX_CORPUS` at a folder
//! of `.docx` files (the test skips without it).
//!
//! `KEY_DOCX_CORPUS=… cargo test --release -p wordcraft-engine --test incremental_layout -- --nocapture`

use serde_json::json;
use wordcraft_engine::Session;

#[test]
fn editing_real_documents_lays_them_out_as_a_full_layout_does() {
    let Some(dir) = std::env::var_os("KEY_DOCX_CORPUS") else {
        eprintln!("skipped: KEY_DOCX_CORPUS is not set");
        return;
    };
    // Every incremental layout is checked against a full one (a difference panics).
    wordcraft_layout::verify_incremental(true);
    let mut files: Vec<_> = std::fs::read_dir(dir).expect("corpus folder").filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "docx"));
    files.sort();
    assert!(!files.is_empty(), "no .docx files in KEY_DOCX_CORPUS");
    for path in files {
        let mut s = Session::new(wordcraft_engine::doc::Document::new());
        s.run("file.open", &json!({"path": path})).expect("opens");
        s.layout();
        let (mut edits, mut incremental) = (0, 0);
        for k in 0..10 {
            let paras: Vec<usize> = (0..s.doc.body.len()).filter(|&i| s.doc.body[i].as_para().is_some_and(|p| p.len() > 20)).collect();
            let Some(&b) = paras.get(paras.len() * k / 10) else { continue };
            let Some(text) = s.doc.body[b].as_para().map(|p| p.text.clone()) else { continue };
            let off = (text.len() / 2..=text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(0);
            s.run("caret.set", &json!({"pos": {"story": "body", "path": [b], "off": off}})).expect("caret");
            let steps: [(&str, serde_json::Value); 7] = [
                ("text.insert", json!({"text": "x"})),
                ("text.insert", json!({"text": " and a few more words, enough to take another line or two of the paragraph"})),
                ("text.newParagraph", json!({})),
                ("text.insert", json!({"text": "A new paragraph."})),
                ("text.newParagraph", json!({})),
                ("text.backspace", json!({})),
                ("text.backspace", json!({})),
            ];
            for (id, params) in steps {
                if s.run(id, &params).is_err() {
                    continue;
                }
                s.layout();
                edits += 1;
                incremental += usize::from(s.layout_was_incremental());
            }
        }
        eprintln!("{}: {incremental} of {edits} edits laid out incrementally", path.display());
    }
    wordcraft_layout::verify_incremental(false);
}
