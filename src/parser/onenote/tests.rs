use scraper::Html;

use super::patch::*;
use super::render::*;
use super::*;
use crate::models::OnenoteScope;
use crate::models::*;

fn sample_summary(title: &str) -> OnenotePageSummary {
    OnenotePageSummary {
        page_key: "me|page-1".to_string(),
        id: "page-1".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec-1".to_string(),
        section_name: Some("스프린트".to_string()),
        notebook_id: Some("nb-1".to_string()),
        notebook_name: Some("엔지니어링".to_string()),
        title: title.to_string(),
        level: 0,
        order: 0,
        created_at: Some("2026-11-15T09:00:00Z".to_string()),
        last_modified_at: Some("2026-11-15T09:30:00Z".to_string()),
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    }
}

#[test]
fn test_parse_real_world_onenote_xhtml() {
    let raw_xhtml = r#"<!DOCTYPE html>
<html lang="ko-KR">
  <head>
<title>v0.3.0 아키텍처 회의록</title>
<meta name="created" content="2026-11-15T09:00:00Z" />
  </head>
  <body data-absolute-enabled="true" style="font-family:Calibri;font-size:11pt">
<div id="div:{33f8a242-aaaa-bbbb-cccc-000000000001}{32}" style="position:absolute;left:48px;top:115px;width:624px">
  <h1 id="h1:{guid}{10}" data-tag="important">핵심 마일스톤</h1>
  <p id="p:{guid}{11}" data-tag="to-do">XHTML 파서 작성 <a href="https://learn.microsoft.com/graph"><b>Graph 문서</b></a></p>
  <p id="p:{guid}{12}" data-tag="to-do:completed,important"><span style="font-style:italic;text-decoration:underline">모델 정의</span> 확정</p>
  <ul id="ul:{guid}{20}">
    <li id="li:{guid}{21}">상위 항목
      <ol id="ol:{guid}{22}">
        <li id="li:{guid}{23}" data-tag="to-do">중첩 할일 1</li>
        <li id="li:{guid}{24}">중첩 항목 2</li>
      </ol>
    </li>
  </ul>
  <table id="table:{guid}{30}" border="1">
    <tr>
      <th>모듈</th>
      <th>담당</th>
    </tr>
    <tr>
      <td><p>parser</p><p>onenote.rs</p></td>
      <td><p><span style="font-family:Consolas">Track 2</span></p></td>
    </tr>
  </table>
  <pre id="pre:{guid}{40}"><code class="language-rust">fn main() {
println!("hello onenote");
}</code></pre>
  <p id="p:{guid}{50}"><img id="img:{guid}{51}" src="https://graph.microsoft.com/v1.0/me/onenote/resources/thumb1/$value" data-fullres-src="https://graph.microsoft.com/v1.0/me/onenote/resources/full1/$value" data-src-type="image/png" width="800" height="600" alt="시스템 다이어그램" /></p>
  <img src="" width="1" height="1" />
  <object id="obj:{guid}{60}" data="https://graph.microsoft.com/v1.0/me/onenote/resources/pdf1/$value" data-attachment="spec.pdf" type="application/pdf" />
  <hr id="hr:{guid}{70}" />
</div>
  </body>
</html>"#;

    let detail = parse_onenote_page_xhtml(sample_summary("(Untitled)"), raw_xhtml);

    assert_eq!(detail.summary.title, "v0.3.0 아키텍처 회의록");
    assert!(detail.summary.has_todo);
    assert!(detail
        .summary
        .preview_text
        .as_deref()
        .is_some_and(|p| p.contains("핵심 마일스톤") && p.chars().count() <= 140));
    assert_eq!(
        detail.primary_div_id.as_deref(),
        Some("div:{33f8a242-aaaa-bbbb-cccc-000000000001}{32}")
    );

    // Verify blocks in exact document order:
    // 0: H1, 1: Todo(false), 2: Todo(true), 3: LI(depth 0), 4: LI(depth 1, Todo), 5: LI(depth 1),
    // 6: Table, 7: CodeBlock, 8: Image, 9: Attachment, 10: Divider
    assert_eq!(detail.blocks.len(), 11);

    assert_eq!(
        detail.blocks[0].element_id.as_deref(),
        Some("h1:{guid}{10}")
    );
    assert_eq!(detail.blocks[0].tag, Some(OnenoteTagKind::Important));
    assert!(matches!(
        detail.blocks[0].kind,
        OnenoteBlockKind::Heading { level: 1, .. }
    ));

    assert_eq!(detail.blocks[1].element_id.as_deref(), Some("p:{guid}{11}"));
    assert_eq!(
        detail.blocks[1].tag,
        Some(OnenoteTagKind::Todo { completed: false })
    );
    assert!(detail.blocks[1].raw_html.is_some());

    // Comma-separated `to-do:completed,important` prioritizes Todo { completed: true }
    assert_eq!(
        detail.blocks[2].tag,
        Some(OnenoteTagKind::Todo { completed: true })
    );
    if let OnenoteBlockKind::Paragraph { spans } = &detail.blocks[2].kind {
        assert!(spans[0].style.italic);
        assert!(spans[0].style.underline);
    } else {
        panic!("expected Paragraph for block 2");
    }

    // Nested list items
    assert!(matches!(
        &detail.blocks[3].kind,
        OnenoteBlockKind::ListItem {
            ordered: false,
            index: None,
            depth: 0,
            ..
        }
    ));
    if let OnenoteBlockKind::ListItem { spans, .. } = &detail.blocks[3].kind {
        assert_eq!(spans_to_plain(spans), "상위 항목");
    }
    assert_eq!(
        detail.blocks[4].element_id.as_deref(),
        Some("li:{guid}{23}")
    );
    assert_eq!(
        detail.blocks[4].tag,
        Some(OnenoteTagKind::Todo { completed: false })
    );
    assert!(matches!(
        &detail.blocks[4].kind,
        OnenoteBlockKind::ListItem {
            ordered: true,
            index: Some(1),
            depth: 1,
            ..
        }
    ));
    assert!(matches!(
        &detail.blocks[5].kind,
        OnenoteBlockKind::ListItem {
            ordered: true,
            index: Some(2),
            depth: 1,
            ..
        }
    ));

    // Table with multi-<p> cell and Consolas inline code
    if let OnenoteBlockKind::Table { headers, rows } = &detail.blocks[6].kind {
        assert_eq!(headers.len(), 2);
        assert_eq!(spans_to_plain(&headers[0]), "모듈");
        assert_eq!(rows.len(), 1);
        assert_eq!(spans_to_plain(&rows[0][0]), "parser / onenote.rs");
        assert!(rows[0][1][0].style.code);
    } else {
        panic!("expected Table for block 6");
    }

    // Code block
    if let OnenoteBlockKind::CodeBlock { lang, code } = &detail.blocks[7].kind {
        assert_eq!(lang.as_deref(), Some("rust"));
        assert!(code.contains("println!(\"hello onenote\");"));
    } else {
        panic!("expected CodeBlock for block 7");
    }

    // Image + Attachment resources (spacer 1x1 empty-src img ignored)
    assert_eq!(detail.resources.len(), 2);
    assert!(detail.resources[0].is_image);
    assert_eq!(
        detail.resources[0].resource_url,
        "https://graph.microsoft.com/v1.0/me/onenote/resources/full1/$value"
    );
    assert!(!detail.resources[1].is_image);
    assert_eq!(detail.resources[1].file_name.as_deref(), Some("spec.pdf"));

    if let OnenoteBlockKind::Image {
        resource_index,
        src,
        alt,
        width,
        height,
    } = &detail.blocks[8].kind
    {
        assert_eq!(*resource_index, 0);
        assert!(src.ends_with("/full1/$value"));
        assert_eq!(alt.as_deref(), Some("시스템 다이어그램"));
        assert_eq!(*width, Some(800));
        assert_eq!(*height, Some(600));
    } else {
        panic!("expected Image for block 8");
    }

    if let OnenoteBlockKind::Attachment {
        resource_index,
        name,
        mime_type,
        ..
    } = &detail.blocks[9].kind
    {
        assert_eq!(*resource_index, 1);
        assert_eq!(name, "spec.pdf");
        assert_eq!(mime_type, "application/pdf");
    } else {
        panic!("expected Attachment for block 9");
    }

    assert!(matches!(detail.blocks[10].kind, OnenoteBlockKind::Divider));
    assert!(detail.body_markdown.contains("- [ ] XHTML 파서 작성"));
    assert!(detail
        .body_markdown
        .contains("- [x] <u>*모델 정의*</u> 확정"));
    assert!(detail.body_plain.contains("[Attachment: spec.pdf]"));
}

#[test]
fn test_toggle_todo_and_set_tag_preserve_inner_html() {
    let block = OnenoteBlock {
        element_id: Some("p:{33f8a242-1234}{40}".to_string()),
        tag: Some(OnenoteTagKind::Todo { completed: false }),
        raw_html: Some(
            r#"<p id="p:{33f8a242-1234}{40}" data-custom-data-tag="keep" data-tag="to-do,important">배포 전 <a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a> 확인</p>"#
                .to_string(),
        ),
        kind: OnenoteBlockKind::Paragraph {
            spans: vec![RichSpan::plain("배포 전 체크리스트 확인")],
        },
    };

    // Unchecked -> Completed
    let (cmd1, completed1) = build_toggle_todo_patch(&block).expect("should toggle todo");
    assert!(completed1);
    assert_eq!(cmd1.target, "p:{33f8a242-1234}{40}");
    assert_eq!(cmd1.action, "replace");
    assert!(cmd1.content.contains(r#"data-custom-data-tag="keep""#));
    assert!(cmd1
        .content
        .contains(r#"data-tag="to-do:completed,important""#));
    assert!(cmd1
        .content
        .contains(r#"<a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a>"#));

    // Completed -> Unchecked
    let mut completed_block = block.clone();
    completed_block.tag = Some(OnenoteTagKind::Todo { completed: true });
    completed_block.raw_html = Some(cmd1.content);
    let (cmd2, completed2) = build_toggle_todo_patch(&completed_block).expect("should toggle back");
    assert!(!completed2);
    assert!(cmd2.content.contains(r#"data-tag="to-do,important""#));
    assert!(cmd2
        .content
        .contains(r#"<a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a>"#));

    // Non-todo block returns None on Space toggle, while build_set_tag_patch works
    let heading_block = OnenoteBlock {
        element_id: Some("h1:{1}{2}".to_string()),
        tag: None,
        raw_html: Some(r#"<h1 id="h1:{1}{2}">제목</h1>"#.to_string()),
        kind: OnenoteBlockKind::Heading {
            level: 1,
            spans: vec![RichSpan::plain("제목")],
        },
    };
    assert!(build_toggle_todo_patch(&heading_block).is_none());

    let set_cmd = build_set_tag_patch(&heading_block, Some(OnenoteTagKind::Question)).unwrap();
    assert_eq!(
        set_cmd.content,
        r#"<h1 id="h1:{1}{2}" data-tag="question">제목</h1>"#
    );

    let clear_cmd = build_set_tag_patch(
        &OnenoteBlock {
            raw_html: Some(set_cmd.content),
            ..heading_block
        },
        None,
    )
    .unwrap();
    assert_eq!(clear_cmd.content, r#"<h1 id="h1:{1}{2}">제목</h1>"#);
}

#[test]
fn test_markdown_to_onenote_xhtml_roundtrip_and_self_closing_tags() {
    let md = "\
# 스프린트 계획

- [ ] API 스펙 확정
- [x] **DB 스키마** 리뷰 *완료* ~~보류~~ `v0.3` [링크](https://example.com?x=1&y=2)

[★] 배포 일정 엄수
[?] 권한 스코프 추가 필요?

- 백엔드
  1. 파서 구현
  2. 스토리지 연동

> 첫째 인용
> 둘째 인용

| 항목 | 상태 |
| --- | --- |
| 파서 | 완료 |
| 테스트 | 진행중 |

```rust
let ok = 1 < 2 && 3 > 1;
```

첫 줄
둘째 줄 `<unsafe>` <raw-xss>

---";

    let img = InlineImageUpload {
        temp_id: "shot1".to_string(),
        mime_type: "image/png".to_string(),
        bytes: vec![137, 80, 78, 71],
        file_name: Some("preview.png".to_string()),
    };

    let xhtml_frag = markdown_to_onenote_html_fragment(md, std::slice::from_ref(&img));

    // Verify valid self-closing XHTML void tags and inline tags
    assert!(xhtml_frag.contains("<h1>스프린트 계획</h1>"));
    assert!(xhtml_frag.contains(r#"<p data-tag="to-do">API 스펙 확정</p>"#));
    assert!(xhtml_frag.contains(
        r#"<p data-tag="to-do:completed"><strong>DB 스키마</strong> 리뷰 <em>완료</em> <s>보류</s> <code>v0.3</code> <a href="https://example.com?x=1&amp;y=2">링크</a></p>"#
    ));
    assert!(xhtml_frag.contains(r#"<p data-tag="important">배포 일정 엄수</p>"#));
    assert!(xhtml_frag.contains(r#"<p data-tag="question">권한 스코프 추가 필요?</p>"#));
    assert!(xhtml_frag
        .contains("<ul><li>백엔드<ol><li>파서 구현</li><li>스토리지 연동</li></ol></li></ul>"));
    assert!(xhtml_frag.contains("<blockquote>첫째 인용<br />둘째 인용</blockquote>"));
    assert!(xhtml_frag.contains(
        r#"<table border="1"><tr><th>항목</th><th>상태</th></tr><tr><td>파서</td><td>완료</td></tr><tr><td>테스트</td><td>진행중</td></tr></table>"#
    ));
    assert!(xhtml_frag.contains(
        r#"<pre><code class="language-rust">let ok = 1 &lt; 2 &amp;&amp; 3 &gt; 1;</code></pre>"#
    ));
    assert!(xhtml_frag.contains("첫 줄<br />둘째 줄 <code>&lt;unsafe&gt;</code> &lt;raw-xss&gt;"));
    assert!(!xhtml_frag.contains("<raw-xss>"));
    assert!(xhtml_frag.contains("<hr />"));
    assert!(xhtml_frag.contains(r#"<p><img src="name:shot1" alt="preview.png" /></p>"#));

    // Parse the generated XHTML back into OnenotePageDetail!
    let wrapped = format!(
        "<!DOCTYPE html><html><head><title>스프린트 계획</title></head><body><div id=\"div:1\">{xhtml_frag}</div></body></html>"
    );
    let reparsed = parse_onenote_page_xhtml(sample_summary(""), &wrapped);
    assert_eq!(reparsed.summary.title, "스프린트 계획");
    assert!(reparsed.summary.has_todo);
    assert!(reparsed.body_markdown.contains("- [ ] API 스펙 확정"));
    assert!(reparsed.body_markdown.contains("- [x] **DB 스키마**"));
    assert!(reparsed.body_markdown.contains("| 항목 | 상태 |"));
    assert!(reparsed.body_markdown.contains("```rust"));
    assert_eq!(reparsed.resources.len(), 1);
    assert_eq!(reparsed.resources[0].resource_url, "name:shot1");
}

#[test]
fn page_updates_target_existing_text_without_replacing_layout() {
    let detail = parse_onenote_page_xhtml(
        sample_summary("Status"),
        r#"<html><body>
            <div id="div:left" style="position:absolute;left:0">
                <p id="p:status" data-id="status" style="text-align:center"><span style="color:#008800">READY</span> <a href="https://example.invalid">Evidence</a><img src="https://example.invalid/image" alt="Chart" width="48"></p>
                <table id="table:keep"><tr><td>Canary</td></tr></table>
            </div>
            <div id="div:right" style="position:absolute;left:100px"><p id="p:keep">Side panel sentinel</p></div>
        </body></html>"#,
    );
    assert!(
        build_replace_page_body_commands(&detail, None, &detail.body_markdown)
            .unwrap()
            .is_empty()
    );
    let title = build_replace_page_body_commands(
        &detail,
        Some("Updated & verified"),
        &detail.body_markdown,
    )
    .unwrap();
    assert_eq!(
        title,
        [replace_element("title", "Updated &amp; verified".into())]
    );

    let markdown = detail.body_markdown.replace("READY", "APPROVED");
    let commands = build_replace_page_body_commands(&detail, None, &markdown).unwrap();
    let explicit = build_replace_block_text_patch(&detail, "p:status", "READY", "APPROVED")
        .unwrap()
        .unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].target, explicit.target);
    assert_eq!(commands[0].action, explicit.action);
    assert_eq!(
        Html::parse_fragment(&commands[0].content),
        Html::parse_fragment(&explicit.content)
    );
    let expected = find_block_by_element_id(&detail, "p:status")
        .unwrap()
        .raw_html
        .as_ref()
        .unwrap()
        .replace("READY", "APPROVED");
    assert_eq!(commands[0].target, "p:status");
    assert_eq!(
        Html::parse_fragment(&commands[0].content),
        Html::parse_fragment(&expected)
    );

    let error = build_replace_page_body_commands(&detail, None, "Flatten the page").unwrap_err();
    assert!(error.to_string().contains("--block-id"));
    let error = build_checked_block_replacement(&detail, "div:left", "No layout").unwrap_err();
    assert!(error.to_string().contains("Graph does not support"));
}

#[test]
fn block_text_replace_counts_visible_text_across_inline_formatting_and_respects_boundaries() {
    // 1. Duplicate where the second occurrence crosses <b> boundary must be rejected as ambiguous.
    let both_detail = parse_onenote_page_xhtml(
        sample_summary("Dup across bold"),
        r#"<html><body>
            <div id="div:left" style="position:absolute;left:0">
                <p id="p:test">alpha beta / alpha <b>beta</b></p>
            </div>
            <div id="div:right" style="position:absolute;left:100px"><p id="p:side">untouched</p></div>
        </body></html>"#,
    );
    let err =
        build_replace_block_text_patch(&both_detail, "p:test", "alpha beta", "NEW").unwrap_err();
    assert!(
        err.to_string().contains("ambiguous"),
        "expected ambiguity error, got: {err}"
    );
    // Even a no-op replacement on an ambiguous phrase must fail.
    let err = build_replace_block_text_patch(&both_detail, "p:test", "alpha beta", "alpha beta")
        .unwrap_err();
    assert!(err.to_string().contains("ambiguous"));

    // Reversed order (first crosses <b>, second is plain) must also be rejected as ambiguous.
    let rev_detail = parse_onenote_page_xhtml(
        sample_summary("Dup reversed"),
        r#"<html><body><div id="div:1"><p id="p:test">alpha <b>beta</b> / alpha beta</p></div></body></html>"#,
    );
    let err =
        build_replace_block_text_patch(&rev_detail, "p:test", "alpha beta", "NEW").unwrap_err();
    assert!(err.to_string().contains("ambiguous"));

    // 2. Single occurrence spanning a formatting boundary must be rejected.
    let split_detail = parse_onenote_page_xhtml(
        sample_summary("Split bold"),
        r#"<html><body><div id="div:1"><p id="p:test">alpha <b>beta</b></p></div></body></html>"#,
    );
    let err =
        build_replace_block_text_patch(&split_detail, "p:test", "alpha beta", "NEW").unwrap_err();
    assert!(err.to_string().contains("single text node"));

    // 3. Unique occurrence succeeds and preserves inline HTML + no-op returns None.
    let unique_detail = parse_onenote_page_xhtml(
        sample_summary("Unique"),
        r#"<html><body>
            <div id="div:left" style="position:absolute;left:0">
                <p id="p:test"><a href="https://example.invalid">ref</a> <b>alpha</b> beta</p>
            </div>
            <div id="div:right" style="position:absolute;left:100px"><p id="p:side">untouched</p></div>
        </body></html>"#,
    );
    let patch = build_replace_block_text_patch(&unique_detail, "p:test", "alpha", "NEW")
        .unwrap()
        .expect("unique replacement emits one patch");
    assert_eq!(patch.target, "p:test");
    assert_eq!(patch.action, "replace");
    assert_eq!(
        Html::parse_fragment(&patch.content),
        Html::parse_fragment(
            r#"<p id="p:test"><a href="https://example.invalid">ref</a> <b>NEW</b> beta</p>"#
        )
    );
    assert!(
        build_replace_block_text_patch(&unique_detail, "p:test", "alpha", "alpha")
            .unwrap()
            .is_none()
    );

    // 4. Line breaks (<br />), paragraphs (<p>), and table cells (<td>) preserve boundaries:
    //    - text across a boundary does NOT falsely concatenate into a duplicate match
    //    - duplicate matches in separate lines/cells of the same target block ARE detected
    let boundary_detail = parse_onenote_page_xhtml(
        sample_summary("Boundaries"),
        r#"<html><body>
            <div id="div:1">
                <p id="p:br-unique">alpha beta / alpha <br />beta</p>
                <p id="p:br-dup">alpha beta<br />alpha <b>beta</b></p>
                <table id="table:unique">
                    <tr><td>alpha </td><td>beta</td></tr>
                    <tr><td>alpha beta</td><td>keep</td></tr>
                </table>
                <table id="table:dup">
                    <tr><td>alpha beta</td><td>alpha <b>beta</b></td></tr>
                </table>
            </div>
        </body></html>"#,
    );
    let br_patch =
        build_replace_block_text_patch(&boundary_detail, "p:br-unique", "alpha beta", "NEW")
            .unwrap()
            .expect("line break must not merge 'alpha ' + 'beta' into a duplicate");
    assert!(br_patch.content.contains("NEW / alpha "));

    let br_dup_err =
        build_replace_block_text_patch(&boundary_detail, "p:br-dup", "alpha beta", "NEW")
            .unwrap_err();
    assert!(br_dup_err.to_string().contains("ambiguous"));

    let tbl_patch =
        build_replace_block_text_patch(&boundary_detail, "table:unique", "alpha beta", "NEW")
            .unwrap()
            .expect("table cell boundary must not merge adjacent cells");
    assert!(tbl_patch.content.contains("<td>NEW</td>"));
    assert!(tbl_patch.content.contains("<td>alpha </td>"));

    let tbl_dup_err =
        build_replace_block_text_patch(&boundary_detail, "table:dup", "alpha beta", "NEW")
            .unwrap_err();
    assert!(tbl_dup_err.to_string().contains("ambiguous"));
}

#[test]
fn implicit_page_update_keeps_exact_node_alignment_while_explicit_block_replace_rejects_visible_duplicate(
) {
    // Single-div page: explicit block replace rejects the visible duplicate across <b>,
    // while implicit full-page Markdown update keeps exact-node replacement on p:test
    // instead of falling back to replacing div:only structurally.
    let single_div = parse_onenote_page_xhtml(
        sample_summary("Single Div"),
        r#"<html><body><div id="div:only"><p id="p:test" style="text-align:center">alpha beta / alpha <b>beta</b></p></div></body></html>"#,
    );
    assert!(
        build_replace_block_text_patch(&single_div, "p:test", "alpha beta", "NEW")
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    let single_edited_md = single_div.body_markdown.replacen("alpha beta", "NEW", 1);
    let single_cmds =
        build_replace_page_body_commands(&single_div, None, &single_edited_md).unwrap();
    assert_eq!(single_cmds.len(), 1);
    assert_eq!(
        single_cmds[0].target, "p:test",
        "implicit page update must target p:test surgically rather than replacing div:only"
    );
    assert_eq!(
        Html::parse_fragment(&single_cmds[0].content),
        Html::parse_fragment(
            r#"<p id="p:test" style="text-align:center">NEW / alpha <b>beta</b></p>"#
        )
    );

    // Multi-region page: implicit full-page Markdown update still edits p:test surgically
    // and preserves the sibling region and inline bold formatting.
    let multi_region = parse_onenote_page_xhtml(
        sample_summary("Multi Region"),
        r#"<html><body>
            <div id="div:left" style="position:absolute;left:0">
                <p id="p:test">alpha beta / alpha <b>beta</b></p>
            </div>
            <div id="div:right" style="position:absolute;left:100px">
                <p id="p:side">untouched</p>
            </div>
        </body></html>"#,
    );
    assert!(
        build_replace_block_text_patch(&multi_region, "p:test", "alpha beta", "NEW")
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    let multi_edited_md = multi_region.body_markdown.replacen("alpha beta", "NEW", 1);
    let multi_cmds =
        build_replace_page_body_commands(&multi_region, None, &multi_edited_md).unwrap();
    assert_eq!(multi_cmds.len(), 1);
    assert_eq!(multi_cmds[0].target, "p:test");
    assert_eq!(
        Html::parse_fragment(&multi_cmds[0].content),
        Html::parse_fragment(r#"<p id="p:test">NEW / alpha <b>beta</b></p>"#)
    );
}

#[test]
fn changed_body_without_generated_ids_rejects_replacement() {
    let detail = parse_onenote_page_xhtml(
        sample_summary("No IDs"),
        "<html><body><div><p>Before replacement</p></div></body></html>",
    );
    let error = build_replace_page_body_commands(&detail, None, "After replacement").unwrap_err();
    assert!(error.to_string().contains("no generated ID"));
    assert!(error.to_string().contains("append"));
}

#[test]
fn single_outline_structural_edits_use_legal_child_actions() {
    // Shape of `GET .../content?includeIDs=true`: one absolutely positioned outline.
    let page = |children: &str| {
        let xhtml = r#"<html lang="en-US"><head><title>Weekly sync</title><meta name="created" content="2026-12-01T09:00:00.0000000" /></head>
<body data-absolute-enabled="true" style="font-family:Calibri;font-size:11pt">
<div id="div:{0f6e}{37}" data-id="_default" style="position:absolute;left:48px;top:120px;width:624px">
CHILDREN
</div>
</body></html>"#;
        parse_onenote_page_xhtml(
            sample_summary("Weekly sync"),
            &xhtml.replace("CHILDREN", children),
        )
    };
    let detail = page(
        r#"<p id="p:{0f6e}{38}" style="margin-top:0pt;margin-bottom:0pt">Agenda</p>
<p id="p:{0f6e}{40}" style="margin-top:0pt;margin-bottom:0pt"><span style="color:#008800">Decisions</span> stay</p>
<table id="table:{0f6e}{41}" style="border:1px solid;border-collapse:collapse"><tr id="tr:{0f6e}{42}"><td id="td:{0f6e}{43}">Owner</td></tr></table>
<p id="p:{0f6e}{44}" style="margin-top:0pt;margin-bottom:0pt">Follow-up</p>"#,
    );
    let md = detail.body_markdown.clone();
    let plan = |markdown: &str| {
        build_replace_page_body_commands(&detail, None, markdown)
            .unwrap()
            .into_iter()
            .map(|cmd| {
                let content = Html::parse_fragment(&cmd.content)
                    .root_element()
                    .inner_html();
                (cmd.target, cmd.action, cmd.position, content)
            })
            .collect::<Vec<_>>()
    };
    let cmd = |target: &str, action: &str, position: Option<&str>, content: &str| {
        (
            target.to_owned(),
            action.to_owned(),
            position.map(str::to_owned),
            content.to_owned(),
        )
    };

    // A new paragraph lands next to its neighbour; every sibling stays untouched.
    assert_eq!(
        plan(&md.replacen("Agenda", "Agenda\n\nNew topic", 1)),
        [cmd("p:{0f6e}{38}", "insert", None, "<p>New topic</p>")]
    );
    assert_eq!(
        plan(&format!("{md}\n\nWrap-up")),
        [cmd("div:{0f6e}{37}", "append", None, "<p>Wrap-up</p>")]
    );
    assert_eq!(
        plan(&format!("Intro\n\n{md}")),
        [cmd(
            "div:{0f6e}{37}",
            "append",
            Some("before"),
            "<p>Intro</p>"
        )]
    );
    // Removed paragraphs are blanked; a rewritten run replaces its first child only.
    assert_eq!(
        plan(&md.replacen("Agenda", "", 1)),
        [cmd("p:{0f6e}{38}", "replace", None, "<p></p>")]
    );
    assert_eq!(
        plan("Agenda\n\nRewritten\n\nFollow-up"),
        [
            cmd("p:{0f6e}{40}", "replace", None, "<p>Rewritten</p>"),
            cmd("table:{0f6e}{41}", "replace", None, "<p></p>"),
        ]
    );

    // An empty outline only accepts append.
    let empty = page("");
    let cmds = build_replace_page_body_commands(&empty, None, "First note").unwrap();
    assert_eq!(
        (cmds.len(), cmds[0].target.as_str(), cmds[0].action.as_str()),
        (1, "div:{0f6e}{37}", "append")
    );

    // Unidentifiable children and multi-outline flattening keep the refusal.
    let anonymous = page("<p>Anonymous</p>");
    let error = build_replace_page_body_commands(&anonymous, None, "Other").unwrap_err();
    assert!(error.to_string().contains("no generated ID"), "{error}");
    let two_regions = page(
        r#"<p id="p:{0f6e}{38}">Left</p></div><div id="div:{0f6e}{50}" style="position:absolute;left:400px"><p id="p:{0f6e}{51}">Right</p>"#,
    );
    let error =
        build_replace_page_body_commands(&two_regions, None, "Flatten the page").unwrap_err();
    assert!(error.to_string().contains("regions"), "{error}");
}

#[test]
fn test_multipart_new_page_and_append_payloads_and_page_replace() {
    // 1. Single-part new page (no images)
    let simple_page = OutgoingOnenotePage {
        title: "단일 페이지 & <테스트>".to_string(),
        markdown_body: "본문 내용".to_string(),
        inline_images: Vec::new(),
        level: None,
    };
    let (bytes_single, ct_single) = compile_new_page_payload(&simple_page);
    assert_eq!(ct_single, "application/xhtml+xml; charset=utf-8");
    let xhtml_str = String::from_utf8(bytes_single).unwrap();
    assert!(xhtml_str.contains("<title>단일 페이지 &amp; &lt;테스트&gt;</title>"));
    assert!(xhtml_str.contains("<meta name=\"created\" content=\""));
    assert!(xhtml_str.contains("<p>본문 내용</p>"));

    // 2. Multipart new page (with inline image)
    let img = InlineImageUpload {
        temp_id: "part1".to_string(),
        mime_type: "image/png".to_string(),
        bytes: vec![0x89, b'P', b'N', b'G'],
        file_name: Some("diagram.png".to_string()),
    };
    let multi_page = OutgoingOnenotePage {
        title: "이미지 페이지".to_string(),
        markdown_body: "설명 텍스트".to_string(),
        inline_images: vec![img.clone()],
        level: Some(1),
    };
    let (bytes_multi, ct_multi) = compile_new_page_payload(&multi_page);
    let boundary = ct_multi
        .strip_prefix("multipart/form-data; boundary=")
        .expect("expected multipart content-type");
    let multi_lossy = String::from_utf8_lossy(&bytes_multi);
    assert!(multi_lossy.contains(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"Presentation\""
    )));
    assert!(multi_lossy.contains("Content-Type: application/xhtml+xml; charset=utf-8"));
    assert!(multi_lossy.contains("src=\"name:part1\""));
    assert!(multi_lossy
        .contains("Content-Disposition: form-data; name=\"part1\"; filename=\"diagram.png\""));
    assert!(multi_lossy.ends_with(&format!("--{boundary}--\r\n")));

    // 3. Append payload: JSON without images, Multipart with images
    let (append_json, append_ct) =
        build_append_markdown_payload(Some("div:{abc}{32}"), "- [ ] 추가 할일", &[]);
    assert_eq!(append_ct, "application/json");
    let parsed_cmds: Vec<OnenotePatchCommand> = serde_json::from_slice(&append_json).unwrap();
    assert_eq!(parsed_cmds.len(), 1);
    assert_eq!(parsed_cmds[0].target, "div:{abc}{32}");
    assert_eq!(parsed_cmds[0].action, "append");
    assert_eq!(
        parsed_cmds[0].content,
        r#"<p data-tag="to-do">추가 할일</p>"#
    );

    let (append_mp, append_mp_ct) =
        build_append_markdown_payload(None, "캡처 첨부", std::slice::from_ref(&img));
    assert!(append_mp_ct.starts_with("multipart/form-data; boundary="));
    let append_mp_str = String::from_utf8_lossy(&append_mp);
    assert!(append_mp_str.contains("Content-Disposition: form-data; name=\"Commands\""));
    assert!(append_mp_str.contains("\"target\":\"body\""));
    assert!(append_mp_str.contains("name=\"part1\"; filename=\"diagram.png\""));

    // 4. Replace block & Replace full page body
    let block_patch = build_replace_block_patch("p:{guid}{99}", "**수정됨**");
    assert_eq!(block_patch.target, "p:{guid}{99}");
    assert_eq!(block_patch.action, "replace");
    assert_eq!(block_patch.content, "<p><strong>수정됨</strong></p>");

    let detail = parse_onenote_page_xhtml(
        sample_summary("기존 제목"),
        r#"<html><head><title>기존 제목</title></head><body><div id="div:{main}{1}"><p id="p:1">예전 본문</p></div></body></html>"#,
    );
    let page_cmds =
        build_replace_page_body_commands(&detail, Some("새 제목 & v2"), "## 새 섹션\n\n내용")
            .unwrap();
    assert_eq!(page_cmds.len(), 2);
    assert_eq!(page_cmds[0].target, "title");
    assert_eq!(page_cmds[0].content, "새 제목 &amp; v2");
    assert_eq!(page_cmds[1].target, "div:{main}{1}");
    assert_eq!(page_cmds[1].action, "replace");
    assert_eq!(
        page_cmds[1].content,
        r#"<div id="div:{main}{1}"><h2>새 섹션</h2><p>내용</p></div>"#
    );
}

#[test]
fn regression_onenote_bug_01_widens_anchor_in_node_and_refuses_ambiguous_div_fallback() {
    // UTF-8 repeated-char insertion & repeated-zero replacement inside plain and absolute divs
    for container in [
        r#"<div id="div:abs" style="position:absolute;left:10px">"#,
        r#"<div id="div:plain">"#,
    ] {
        let xhtml = format!(
            r#"<html><body>{container}<p id="p:ko" data-id="ko-1" style="color:navy">안건 안건</p><p id="p:n" data-id="n-1" style="margin:0">000 400 40 400</p><p id="p:sib">유지</p></div></body></html>"#
        );
        let detail = parse_onenote_page_xhtml(sample_summary("UTF8"), &xhtml);
        let edited = detail
            .body_markdown
            .replace("안건 안건", "안건 안건들")
            .replace("400 40 400", "400 45 400");
        let cmds = build_replace_page_body_commands(&detail, None, &edited).unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].target, "p:ko");
        assert_eq!(
            Html::parse_fragment(&cmds[0].content),
            Html::parse_fragment(
                r#"<p id="p:ko" data-id="ko-1" style="color:navy">안건 안건들</p>"#
            )
        );
        assert_eq!(cmds[1].target, "p:n");
        assert_eq!(
            Html::parse_fragment(&cmds[1].content),
            Html::parse_fragment(
                r#"<p id="p:n" data-id="n-1" style="margin:0">000 400 45 400</p>"#
            )
        );
    }

    // Insertion right after heading prefix "# " with repeated char must not latch onto "# "
    let heading_detail = parse_onenote_page_xhtml(
        sample_summary("H"),
        r#"<html><body><div id="div:h"><h1 id="h1:1">a a</h1></div></body></html>"#,
    );
    let h_cmds = build_replace_page_body_commands(&heading_detail, None, "# x a a").unwrap();
    assert_eq!(h_cmds.len(), 1);
    assert_eq!(h_cmds[0].target, "h1:1");
    assert_eq!(
        Html::parse_fragment(&h_cmds[0].content),
        Html::parse_fragment(r#"<h1 id="h1:1">x a a</h1>"#)
    );
}

#[test]
fn unclosed_comment_or_cdata_does_not_swallow_following_paragraphs() {
    for marker in ["<!--", "<![CDATA["] {
        let xhtml = format!("<body><p>Before</p>{marker}<p>Following paragraph</p></body>");
        let detail = parse_onenote_page_xhtml(sample_summary("Recovery"), &xhtml);
        assert_eq!(detail.body_markdown.trim(), "Before\n\nFollowing paragraph");
    }
}

#[test]
fn preserves_tables_in_semantic_containers_and_quotes() {
    let xhtml = r#"<body><section><table><tr><td>Section cell</td></tr></table>
        <blockquote><p>Quote text</p><div><table><tr><td>Quote cell</td></tr></table></div>
        </blockquote></section></body>"#;
    let detail = parse_onenote_page_xhtml(sample_summary("Tables"), xhtml);
    assert!(matches!(
        detail.blocks[0].kind,
        OnenoteBlockKind::Table { .. }
    ));
    assert!(matches!(
        detail.blocks[1].kind,
        OnenoteBlockKind::Quote { .. }
    ));
    assert!(matches!(
        detail.blocks[2].kind,
        OnenoteBlockKind::Table { .. }
    ));
    assert_eq!(detail.blocks.len(), 3);
    assert!(detail.body_markdown.contains("| Section cell |"));
    assert!(detail.body_markdown.contains("| Quote cell |"));
}

#[test]
fn regression_onenote_bug_05_cell_order_nested_table_and_li_child_todos() {
    let xhtml = r#"<html><body>
        <div id="div:1">
            <table id="table:outer">
                <tr>
                    <td>앞<img id="img:1" alt="Diagram" src="https://example.invalid/r1" /><table id="table:inner"><tr><td>INNERCELLZEBRA</td><td>77</td></tr><tr><td>Deep</td><td>Row</td></tr></table>뒤</td>
                </tr>
            </table>
            <ul id="ul:1">
                <li id="li:s"><span style="color:blue" data-tag="to-do,important">Span item</span><ul><li id="li:sub"><span data-tag="to-do">Sub item</span></li></ul></li>
                <li id="li:p_noid"><p data-tag="to-do">No-id p item</p></li>
                <li id="li:p_id"><p id="p:inner" data-tag="to-do:completed">Id p item</p></li>
            </ul>
        </div>
    </body></html>"#;

    let detail = parse_onenote_page_xhtml(sample_summary("B05"), xhtml);
    assert_eq!(detail.blocks[0].element_id.as_deref(), Some("table:outer"));
    if let OnenoteBlockKind::Table { rows, .. } = &detail.blocks[0].kind {
        assert_eq!(
            rows.len(),
            1,
            "outer table must not collect inner table rows"
        );
    } else {
        panic!("expected outer table first");
    }
    let md = &detail.body_markdown;
    assert!(md.find("앞").unwrap() < md.find("![Diagram](https://example.invalid/r1)").unwrap());
    assert!(
        md.find("![Diagram](https://example.invalid/r1)").unwrap()
            < md.find("INNERCELLZEBRA 77").unwrap()
    );
    assert!(md.find("INNERCELLZEBRA 77").unwrap() < md.find("Deep Row").unwrap());
    assert!(md.find("Deep Row").unwrap() < md.find("뒤").unwrap());
    assert_eq!(md.matches("INNERCELLZEBRA").count(), 1);
    assert_eq!(detail.body_plain.matches("INNERCELLZEBRA").count(), 1);

    // li>span with nested ul preserves nested ul & important tag while targeting li:s
    let span_blk = find_block_by_element_id(&detail, "li:s").unwrap();
    assert_eq!(
        span_blk.tag,
        Some(OnenoteTagKind::Todo { completed: false })
    );
    let patch_s = build_todo_state_patch(span_blk, true).unwrap();
    assert_eq!(patch_s.target, "li:s");
    assert_eq!(
        Html::parse_fragment(&patch_s.content),
        Html::parse_fragment(
            r#"<li id="li:s" data-tag="to-do:completed,important"><span style="color:blue">Span item</span><ul><li id="li:sub"><span data-tag="to-do">Sub item</span></li></ul></li>"#
        )
    );

    // li>p without id falls back to li:p_noid
    let p_noid_blk = find_block_by_element_id(&detail, "li:p_noid").unwrap();
    assert_eq!(
        p_noid_blk.tag,
        Some(OnenoteTagKind::Todo { completed: false })
    );
    let patch_pn = build_todo_state_patch(p_noid_blk, true).unwrap();
    assert_eq!(patch_pn.target, "li:p_noid");
    assert_eq!(
        Html::parse_fragment(&patch_pn.content),
        Html::parse_fragment(
            r#"<li id="li:p_noid" data-tag="to-do:completed"><p>No-id p item</p></li>"#
        )
    );

    // li>p with id targets p:inner directly
    let p_id_blk = find_block_by_element_id(&detail, "p:inner").unwrap();
    assert_eq!(p_id_blk.tag, Some(OnenoteTagKind::Todo { completed: true }));
    let patch_pi = build_todo_state_patch(p_id_blk, false).unwrap();
    assert_eq!(patch_pi.target, "p:inner");
    assert_eq!(
        Html::parse_fragment(&patch_pi.content),
        Html::parse_fragment(r#"<p id="p:inner" data-tag="to-do">Id p item</p>"#)
    );
}

#[test]
fn markdown_link_url_keeps_balanced_parentheses() {
    // Balanced parentheses stay inside the URL; trailing text is untouched.
    let html = markdown_to_onenote_html_fragment(
        "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)) is fast",
        &[],
    );
    assert_eq!(
        html,
        r#"<p><a href="https://en.wikipedia.org/wiki/Rust_(programming_language)">Rust</a> is fast</p>"#
    );

    // No parentheses in the URL.
    let html = markdown_to_onenote_html_fragment("[a](https://example.com/u) and (note)", &[]);
    assert_eq!(
        html,
        r#"<p><a href="https://example.com/u">a</a> and (note)</p>"#
    );

    // Nested parentheses.
    let html = markdown_to_onenote_html_fragment("[n](https://h/((x)))!", &[]);
    assert_eq!(html, r#"<p><a href="https://h/((x))">n</a>!</p>"#);

    // Escaped paren inside destination.
    let html = markdown_to_onenote_html_fragment(r"[e](https://h/a\)b) rest", &[]);
    assert_eq!(html, r#"<p><a href="https://h/a)b">e</a> rest</p>"#);

    // Image form with balanced parens.
    let html = markdown_to_onenote_html_fragment("![alt](https://h/a_(1).png)", &[]);
    assert_eq!(
        html,
        r#"<p><img src="https://h/a_(1).png" alt="alt" /></p>"#
    );

    // Empty URL does not emit an unsafe empty <a>.
    let html = markdown_to_onenote_html_fragment("[a]()", &[]);
    assert!(!html.contains("<a "), "{html}");
}

#[test]
fn markdown_to_xhtml_keeps_parenthesised_link_and_image_urls() {
    let html = markdown_to_onenote_html_fragment(
        "See [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)) now.\n\n![diagram](https://h/a_(1).png)",
        &[],
    );
    assert!(
        html.contains(r#"href="https://en.wikipedia.org/wiki/Rust_(programming_language)""#),
        "{html}"
    );
    assert!(html.contains(" now."), "{html}");
    assert!(!html.contains(") now."), "{html}");
    assert!(html.contains("https://h/a_(1).png"), "{html}");
}

#[test]
fn xhtml_walkers_strip_xml_office_svg_canvas_noscript_template_and_display_none() {
    let xhtml = r#"<!DOCTYPE html>
<html>
  <head><title>Noise Check</title><style>.x { color: red; }</style></head>
  <body>
<xml><o:p>meta</o:p></xml>
<svg><desc>secret</desc><rect width="10" height="10"/></svg>
<canvas>canvas-fallback</canvas>
<noscript>noscript-text</noscript>
<template><p>template-text</p></template>
<div style="display:none">hidden</div>
<p>Visible<span style="display: none !important">inline-hidden</span><svg><desc>inline-svg</desc></svg><o:p>inline-op</o:p></p>
<table>
  <tr>
    <td>CellVisible<xml><o:p>cell-meta</o:p></xml><svg><desc>cell-svg</desc></svg><span style="display:none">cell-hidden</span></td>
  </tr>
</table>
  </body>
</html>"#;

    let parsed = parse_onenote_page_xhtml(sample_summary("Noise Check"), xhtml);
    let plain = &parsed.body_plain;
    let md = &parsed.body_markdown;

    assert!(
        plain.contains("Visible"),
        "expected Visible in plain: {plain}"
    );
    assert!(
        plain.contains("CellVisible"),
        "expected CellVisible in plain: {plain}"
    );
    for leaked in [
        "meta",
        "secret",
        "canvas-fallback",
        "noscript-text",
        "template-text",
        "hidden",
        "inline-hidden",
        "inline-svg",
        "inline-op",
        "cell-meta",
        "cell-svg",
        "cell-hidden",
    ] {
        assert!(
            !plain.contains(leaked),
            "leaked noise token '{leaked}' in body_plain:\n{plain}"
        );
        assert!(
            !md.contains(leaked),
            "leaked noise token '{leaked}' in body_markdown:\n{md}"
        );
    }
}
