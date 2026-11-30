use crate::models::{
    OnenoteNotebook, OnenotePageDetail, OnenotePageSummary, OnenoteScope, OnenoteSection,
    OnenoteSectionGroup,
};
use crate::{
    models::{OnenoteBlock, OnenoteBlockKind, OnenoteResource, OnenoteTagKind, RichSpan},
    storage::Storage,
};

fn sample_page_summary(
    scope: OnenoteScope,
    id: &str,
    section_id: &str,
    title: &str,
    order: i32,
    modified_at: &str,
) -> OnenotePageSummary {
    OnenotePageSummary {
        page_key: scope.make_entity_key(id),
        id: id.to_string(),
        scope,
        section_id: section_id.to_string(),
        section_name: None,
        notebook_id: None,
        notebook_name: None,
        title: title.to_string(),
        level: 0,
        order,
        created_at: Some("2026-11-15T08:00:00Z".to_string()),
        last_modified_at: Some(modified_at.to_string()),
        content_url: None,
        web_url: Some(format!("https://onenote.example.com/{id}")),
        preview_text: None,
        has_todo: false,
    }
}

#[test]
fn test_onenote_hierarchy_and_detail_preservation_across_summary_refresh() {
    let storage = Storage::open_in_memory().unwrap();
    let team_scope = OnenoteScope::Group {
        group_id: "g-eng".to_string(),
        group_name: Some("엔지니어링팀".to_string()),
    };

    let notebooks = vec![
        OnenoteNotebook {
            notebook_key: "me|nb-1".to_string(),
            id: "nb-1".to_string(),
            scope: OnenoteScope::Me,
            display_name: "개인 업무 노트".to_string(),
            color: Some("#7719AA".to_string()),
            is_default: true,
            is_shared: false,
            user_role: Some("Owner".to_string()),
            created_at: Some("2026-11-01T00:00:00Z".to_string()),
            last_modified_at: Some("2026-11-15T09:00:00Z".to_string()),
            created_by: Some("홍길동".to_string()),
            web_url: Some("https://onenote.example.com/nb-1".to_string()),
        },
        OnenoteNotebook {
            notebook_key: team_scope.make_entity_key("nb-team"),
            id: "nb-team".to_string(),
            scope: team_scope.clone(),
            display_name: "플랫폼 런북".to_string(),
            color: None,
            is_default: false,
            is_shared: true,
            user_role: Some("Contributor".to_string()),
            created_at: None,
            last_modified_at: None,
            created_by: None,
            web_url: None,
        },
    ];
    storage.upsert_onenote_notebooks(&notebooks).unwrap();
    let listed_nbs = storage.list_onenote_notebooks().unwrap();
    assert_eq!(listed_nbs.len(), 2);
    assert_eq!(listed_nbs[0].notebook_key, "me|nb-1");
    assert_eq!(listed_nbs[1].scope.owner_label(), "엔지니어링팀");

    let sgs = vec![OnenoteSectionGroup {
        section_group_key: "me|sg-1".to_string(),
        id: "sg-1".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb-1".to_string()),
        parent_section_group_id: None,
        display_name: "4분기 프로젝트".to_string(),
        created_at: None,
        last_modified_at: None,
    }];
    storage.upsert_onenote_section_groups(&sgs).unwrap();
    assert_eq!(storage.list_onenote_section_groups().unwrap().len(), 1);

    let sections = vec![
        OnenoteSection {
            section_key: "me|sec-1".to_string(),
            id: "sec-1".to_string(),
            scope: OnenoteScope::Me,
            notebook_id: Some("nb-1".to_string()),
            notebook_name: None, // auto-enriched from onenote_notebooks
            parent_section_group_id: Some("sg-1".to_string()),
            parent_section_group_name: Some("4분기 프로젝트".to_string()),
            display_name: "스프린트 회의록".to_string(),
            color: None,
            is_default: true,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        },
        OnenoteSection {
            section_key: team_scope.make_entity_key("sec-ops"),
            id: "sec-ops".to_string(),
            scope: team_scope.clone(),
            notebook_id: Some("nb-team".to_string()),
            notebook_name: Some("플랫폼 런북".to_string()),
            parent_section_group_id: None,
            parent_section_group_name: None,
            display_name: "장애 대응".to_string(),
            color: None,
            is_default: false,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        },
    ];
    storage.upsert_onenote_sections(&sections).unwrap();

    let all_secs = storage.list_onenote_sections(None).unwrap();
    assert_eq!(all_secs.len(), 2);
    assert_eq!(all_secs[0].notebook_name.as_deref(), Some("개인 업무 노트"));

    let filtered_secs = storage.list_onenote_sections(Some("me|nb-1")).unwrap();
    assert_eq!(filtered_secs.len(), 1);
    assert_eq!(filtered_secs[0].section_key, "me|sec-1");

    // Initial page summaries ordered by (order ASC, last_modified_at DESC)
    let p_second = sample_page_summary(
        OnenoteScope::Me,
        "p-2",
        "sec-1",
        "후속 작업",
        1,
        "2026-11-15T12:00:00Z",
    );
    let p_first_older = sample_page_summary(
        OnenoteScope::Me,
        "p-1a",
        "sec-1",
        "오전 스탠드업",
        0,
        "2026-11-15T09:00:00Z",
    );
    let p_first_newer = sample_page_summary(
        OnenoteScope::Me,
        "p-1b",
        "sec-1",
        "오후 아키텍처 리뷰",
        0,
        "2026-11-15T11:00:00Z",
    );
    storage
        .upsert_onenote_pages(&[p_second, p_first_older, p_first_newer.clone()])
        .unwrap();

    let listed_pages = storage.list_onenote_pages("me|sec-1").unwrap();
    assert_eq!(listed_pages.len(), 3);
    assert_eq!(listed_pages[0].id, "p-1b"); // order 0, newer modified_at
    assert_eq!(listed_pages[1].id, "p-1a"); // order 0, older modified_at
    assert_eq!(listed_pages[2].id, "p-2"); // order 1
    assert_eq!(
        listed_pages[0].section_name.as_deref(),
        Some("스프린트 회의록")
    );
    assert_eq!(
        listed_pages[0].notebook_name.as_deref(),
        Some("개인 업무 노트")
    );

    // Cache full XHTML detail for p-1b
    let mut detail_summary = listed_pages[0].clone();
    detail_summary.preview_text = Some("Kubernetes 클러스터 업그레이드 및 체크리스트".to_string());
    detail_summary.has_todo = true;
    let detail = OnenotePageDetail {
        summary: detail_summary,
        raw_xhtml: "<html><body><p id=\"p:1\" data-tag=\"to-do\">Kubernetes 클러스터 업그레이드</p></body></html>".to_string(),
        body_markdown: "- [ ] Kubernetes 클러스터 업그레이드".to_string(),
        body_plain: "Kubernetes 클러스터 업그레이드 및 체크리스트 검토".to_string(),
        blocks: vec![OnenoteBlock {
            element_id: Some("p:1".to_string()),
            tag: Some(OnenoteTagKind::Todo { completed: false }),
            raw_html: Some("<p id=\"p:1\" data-tag=\"to-do\">Kubernetes 클러스터 업그레이드</p>".to_string()),
            kind: OnenoteBlockKind::Paragraph {
                spans: vec![RichSpan::plain("Kubernetes 클러스터 업그레이드")],
            },
        }],
        resources: vec![OnenoteResource {
            element_id: Some("img:1".to_string()),
            resource_url: "https://graph.microsoft.com/v1.0/me/onenote/resources/r1/content"
                .to_string(),
            fullres_url: None,
            mime_type: "image/png".to_string(),
            file_name: Some("diagram.png".to_string()),
            is_image: true,
            alt_text: Some("다이어그램".to_string()),
        }],
        primary_div_id: Some("div:{1111}{32}".to_string()),
        synced_at: Some("2026-11-15T11:05:00Z".to_string()),
    };
    storage.upsert_onenote_page_detail(&detail).unwrap();

    // Lookup by both composite page_key and raw page_id
    assert_eq!(
        storage.get_onenote_page_detail("me|p-1b").unwrap().unwrap(),
        detail
    );
    assert_eq!(
        storage.get_onenote_page_detail("p-1b").unwrap().unwrap(),
        detail
    );

    // Refreshing page summary (with preview_text=None, has_todo=false, new title) MUST NOT wipe detail_json or body_plain!
    let mut refreshed_summary = p_first_newer;
    refreshed_summary.title = "오후 아키텍처 리뷰 (수정됨)".to_string();
    refreshed_summary.preview_text = None;
    refreshed_summary.has_todo = false;
    storage.upsert_onenote_pages(&[refreshed_summary]).unwrap();

    let preserved_summary = storage.get_onenote_page_summary("p-1b").unwrap().unwrap();
    assert_eq!(preserved_summary.title, "오후 아키텍처 리뷰 (수정됨)");
    assert_eq!(
        preserved_summary.preview_text.as_deref(),
        Some("Kubernetes 클러스터 업그레이드 및 체크리스트")
    );
    assert!(preserved_summary.has_todo);

    let preserved_detail = storage.get_onenote_page_detail("me|p-1b").unwrap().unwrap();
    assert_eq!(
        preserved_detail.summary.title,
        "오후 아키텍처 리뷰 (수정됨)"
    );
    assert_eq!(preserved_detail.blocks.len(), 1);
    assert_eq!(preserved_detail.resources.len(), 1);
    assert_eq!(
        preserved_detail.primary_div_id.as_deref(),
        Some("div:{1111}{32}")
    );
}

#[test]
fn section_reconcile_rewrites_only_changed_or_missing_search_rows() {
    let storage = Storage::open_in_memory().unwrap();
    let stamp = "2026-11-15T09:00:00Z";
    let mut first = sample_page_summary(OnenoteScope::Me, "p1", "sec-a", "OriginalTitle", 0, stamp);
    let mut second = sample_page_summary(OnenoteScope::Me, "p2", "sec-a", "OtherTitle", 1, stamp);
    second.preview_text = Some("PreviewOnly".into());
    let detail = |summary, text| {
        crate::parser::parse_onenote_page_xhtml(
            summary,
            &format!("<html><body><p>{text}</p></body></html>"),
        )
    };
    storage.upsert_onenote_pages(&[second.clone()]).unwrap();
    storage
        .upsert_onenote_page_detail(&detail(first.clone(), "OriginalBody"))
        .unwrap();
    storage
        .conn()
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TEMP TABLE fts_writes (kind TEXT, page_key TEXT);
             CREATE TEMP TRIGGER fts_insert AFTER INSERT ON onenote_fts_content BEGIN
                 INSERT INTO fts_writes VALUES ('insert', new.c0);
             END;
             CREATE TEMP TRIGGER fts_delete AFTER DELETE ON onenote_fts_content BEGIN
                 INSERT INTO fts_writes VALUES ('delete', old.c0);
             END;",
        )
        .unwrap();

    let take_writes = || {
        let conn = storage.conn().lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT kind, page_key FROM fts_writes ORDER BY rowid")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        let writes: Vec<_> = rows.collect::<rusqlite::Result<_>>().unwrap();
        conn.execute("DELETE FROM fts_writes", []).unwrap();
        writes
    };
    let matches = |query: &str, section: Option<&str>| {
        storage
            .search_onenote_pages(query, section, 10)
            .unwrap()
            .into_iter()
            .map(|hit| hit.page_key)
            .collect::<Vec<_>>()
    };
    let reconcile = |section, pages: &[OnenotePageSummary]| {
        storage
            .reconcile_onenote_section_pages(section, pages, true)
            .unwrap();
    };
    let replacement =
        |key: &str| vec![("delete".into(), key.into()), ("insert".into(), key.into())];

    let before = matches("OriginalBody", Some("me|sec-a"));
    assert_eq!(before, ["me|p1"]);
    first.preview_text = Some("Ignored while a body exists".into());
    reconcile("me|sec-a", &[first.clone(), second.clone()]);
    assert!(take_writes().is_empty());
    assert_eq!(matches("OriginalBody", Some("me|sec-a")), before);

    first.title = "RenamedTitle".into();
    first.section_name = Some("RenamedSection".into());
    first.notebook_name = Some("RenamedNotebook".into());
    reconcile("me|sec-a", &[first.clone(), second.clone()]);
    assert_eq!(take_writes(), replacement("me|p1"));
    for query in ["RenamedTitle", "RenamedSection", "RenamedNotebook"] {
        assert_eq!(matches(query, None), ["me|p1"]);
    }
    assert!(matches("OriginalTitle", None).is_empty());

    storage
        .conn()
        .lock()
        .unwrap()
        .execute("DELETE FROM onenote_fts WHERE page_key = 'me|p2'", [])
        .unwrap();
    assert_eq!(take_writes(), [("delete".into(), "me|p2".into())]);
    reconcile("me|sec-a", &[first.clone(), second.clone()]);
    assert_eq!(take_writes(), [("insert".into(), "me|p2".into())]);
    assert_eq!(matches("PreviewOnly", None), ["me|p2"]);

    first.section_id = "sec-b".into();
    reconcile("me|sec-b", &[first.clone()]);
    assert_eq!(take_writes(), replacement("me|p1"));
    assert!(matches("OriginalBody", Some("me|sec-a")).is_empty());
    assert_eq!(matches("OriginalBody", Some("me|sec-b")), ["me|p1"]);

    storage
        .upsert_onenote_page_detail(&detail(first, "EditedBody"))
        .unwrap();
    assert_eq!(take_writes(), replacement("me|p1"));
    assert!(matches("OriginalBody", None).is_empty());
    assert_eq!(matches("EditedBody", None), ["me|p1"]);

    reconcile("me|sec-b", &[]);
    assert_eq!(take_writes(), [("delete".into(), "me|p1".into())]);
    assert!(matches("EditedBody", None).is_empty());
}

#[test]
fn test_onenote_fts5_korean_english_search_and_delete() {
    let storage = Storage::open_in_memory().unwrap();
    let team_scope = OnenoteScope::Group {
        group_id: "g-1".to_string(),
        group_name: Some("인프라팀".to_string()),
    };

    // Page 1: summary-only upsert (title indexed into onenote_fts)
    let mut p1 = sample_page_summary(
        OnenoteScope::Me,
        "pg-budget",
        "sec-fin",
        "2026년도 클라우드 예산 계획",
        0,
        "2026-11-15T09:00:00Z",
    );
    p1.notebook_name = Some("재무 노트".to_string());
    p1.section_name = Some("예산안".to_string());
    storage.upsert_onenote_pages(&[p1]).unwrap();

    // Page 2: full detail upsert in group scope
    let mut p2_sum = sample_page_summary(
        team_scope.clone(),
        "pg-runbook",
        "sec-sre",
        "장애 복구 매뉴얼",
        0,
        "2026-11-15T10:00:00Z",
    );
    p2_sum.notebook_name = Some("SRE 런북".to_string());
    p2_sum.section_name = Some("프로덕션".to_string());
    let p2_detail = OnenotePageDetail {
        summary: p2_sum,
        raw_xhtml: "<html><body><p>PostgreSQL failover 절차 및 복구 명령어 안내</p></body></html>"
            .to_string(),
        body_markdown: "PostgreSQL failover 절차 및 복구 명령어 안내".to_string(),
        body_plain: "PostgreSQL failover 절차 및 복구 명령어 안내".to_string(),
        blocks: Vec::new(),
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: Some("2026-11-15T10:01:00Z".to_string()),
    };
    storage.upsert_onenote_page_detail(&p2_detail).unwrap();

    // >= 3 chars Korean trigram title match on summary-only page
    let hits_ko_title = storage
        .search_onenote_pages("클라우드 예산", None, 10)
        .unwrap();
    assert_eq!(hits_ko_title.len(), 1);
    assert_eq!(hits_ko_title[0].page_key, "me|pg-budget");

    // >= 3 chars English trigram body_plain match
    let hits_en_body = storage
        .search_onenote_pages("postgresql failover", None, 10)
        .unwrap();
    assert_eq!(hits_en_body.len(), 1);
    assert_eq!(hits_en_body[0].page_id, "pg-runbook");
    assert!(hits_en_body[0].snippet.contains("PostgreSQL failover"));

    // < 3 chars 2-character Korean LIKE fallback + section filter
    let hits_two_char = storage
        .search_onenote_pages("예산", Some("me|sec-fin"), 10)
        .unwrap();
    assert_eq!(hits_two_char.len(), 1);
    assert_eq!(hits_two_char[0].page_id, "pg-budget");

    let hits_filtered_out = storage
        .search_onenote_pages("예산", Some("group:g-1|sec-sre"), 10)
        .unwrap();
    assert!(hits_filtered_out.is_empty());

    // Delete removes from both onenote_pages and onenote_fts
    storage.delete_onenote_page("pg-runbook").unwrap();
    assert!(storage
        .get_onenote_page_detail("group:g-1|pg-runbook")
        .unwrap()
        .is_none());
    assert!(storage
        .get_onenote_page_summary("pg-runbook")
        .unwrap()
        .is_none());
    assert!(storage
        .search_onenote_pages("PostgreSQL", None, 10)
        .unwrap()
        .is_empty());
}

#[test]
fn test_upsert_pages_invalidates_stale_detail_when_last_modified_changes() {
    let storage = Storage::open_in_memory().unwrap();
    let initial_mod = "2026-11-15T10:00:00Z";
    let summary = sample_page_summary(
        OnenoteScope::Me,
        "p-stale",
        "sec-1",
        "Initial Spec",
        0,
        initial_mod,
    );
    let detail = OnenotePageDetail {
        summary: OnenotePageSummary {
            preview_text: Some("Original body text".to_string()),
            has_todo: true,
            ..summary.clone()
        },
        raw_xhtml:
            "<html><body><p id=\"p:1\" data-tag=\"to-do\">Original body text</p></body></html>"
                .to_string(),
        body_markdown: "- [ ] Original body text".to_string(),
        body_plain: "Original body text".to_string(),
        blocks: vec![OnenoteBlock {
            element_id: Some("p:1".to_string()),
            tag: Some(OnenoteTagKind::Todo { completed: false }),
            raw_html: None,
            kind: OnenoteBlockKind::Paragraph {
                spans: vec![RichSpan::plain("Original body text")],
            },
        }],
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: Some(initial_mod.to_string()),
    };
    storage.upsert_onenote_page_detail(&detail).unwrap();
    assert!(storage
        .get_onenote_page_detail("me|p-stale")
        .unwrap()
        .is_some());

    // Same last_modified_at preserves detail_json, body_plain, preview_text, and has_todo.
    let mut same_mod_summary = summary.clone();
    same_mod_summary.title = "Renamed Without Content Edit".to_string();
    storage.upsert_onenote_pages(&[same_mod_summary]).unwrap();
    let preserved = storage
        .get_onenote_page_detail("me|p-stale")
        .unwrap()
        .expect("detail should remain cached when last_modified_at is unchanged");
    assert_eq!(preserved.summary.title, "Renamed Without Content Edit");
    assert_eq!(preserved.body_plain, "Original body text");

    // Newer last_modified_at invalidates stale detail_json & body_plain.
    let mut newer_mod_summary = summary;
    newer_mod_summary.title = "Updated Spec".to_string();
    newer_mod_summary.last_modified_at = Some("2026-11-15T11:00:00Z".to_string());

    // Focused refresh keeps the last good body accessible through the typed cache reader.
    storage
        .reconcile_onenote_section_pages_preserving(
            "me|sec-1",
            std::slice::from_ref(&newer_mod_summary),
            false,
            None,
            Some("me|p-stale"),
        )
        .unwrap();
    let open = storage
        .get_onenote_page_detail("me|p-stale")
        .unwrap()
        .unwrap();
    assert_eq!(
        open.summary.last_modified_at,
        newer_mod_summary.last_modified_at
    );
    assert_eq!(open.body_plain, detail.body_plain);
    assert_eq!(open.synced_at, detail.synced_at);
    assert_eq!(
        storage
            .search_onenote_pages("Original body", None, 10)
            .unwrap()
            .len(),
        1
    );

    storage.upsert_onenote_page_detail(&detail).unwrap();
    storage.upsert_onenote_pages(&[newer_mod_summary]).unwrap();

    assert!(
        storage
            .get_onenote_page_detail("me|p-stale")
            .unwrap()
            .is_none(),
        "detail must be invalidated when last_modified_at changes"
    );
    let updated_summary = storage
        .get_onenote_page_summary("me|p-stale")
        .unwrap()
        .unwrap();
    assert_eq!(updated_summary.title, "Updated Spec");
    assert_eq!(
        updated_summary.last_modified_at.as_deref(),
        Some("2026-11-15T11:00:00Z")
    );
    assert!(
        storage
            .search_onenote_pages("Original body", None, 10)
            .unwrap()
            .is_empty(),
        "stale body_plain should be cleared from FTS5 index"
    );
}

#[test]
fn test_reconcile_prunes_deleted_notebooks_sections_and_pages_and_fts() {
    let storage = Storage::open_in_memory().unwrap();
    let nb1 = OnenoteNotebook {
        notebook_key: "me|nb-1".to_string(),
        id: "nb-1".to_string(),
        scope: OnenoteScope::Me,
        display_name: "Active Notebook".to_string(),
        color: None,
        is_default: true,
        is_shared: false,
        user_role: Some("Owner".to_string()),
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    };
    let nb2 = OnenoteNotebook {
        notebook_key: "me|nb-2".to_string(),
        id: "nb-2".to_string(),
        scope: OnenoteScope::Me,
        display_name: "Deleted Notebook".to_string(),
        color: None,
        is_default: false,
        is_shared: false,
        user_role: Some("Owner".to_string()),
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    };
    let sec1 = OnenoteSection {
        section_key: "me|sec-1".to_string(),
        id: "sec-1".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb-1".to_string()),
        notebook_name: Some("Active Notebook".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Kept Section".to_string(),
        color: None,
        is_default: true,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    };
    let sec2 = OnenoteSection {
        section_key: "me|sec-2".to_string(),
        id: "sec-2".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb-2".to_string()),
        notebook_name: Some("Deleted Notebook".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Removed Section".to_string(),
        color: None,
        is_default: false,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    };
    storage
        .upsert_onenote_notebooks(&[nb1.clone(), nb2])
        .unwrap();
    storage
        .upsert_onenote_sections(&[sec1.clone(), sec2])
        .unwrap();

    let p1 = sample_page_summary(
        OnenoteScope::Me,
        "p-1",
        "sec-1",
        "Alpha Architecture Roadmap",
        0,
        "2026-11-15T10:00:00Z",
    );
    let p2 = sample_page_summary(
        OnenoteScope::Me,
        "p-2",
        "sec-1",
        "Beta Removed Page",
        1,
        "2026-11-15T10:05:00Z",
    );
    let p3 = sample_page_summary(
        OnenoteScope::Me,
        "p-3",
        "sec-2",
        "Gamma Orphaned Notebook Page",
        0,
        "2026-11-15T10:10:00Z",
    );
    storage
        .upsert_onenote_pages(&[p1.clone(), p2.clone(), p3])
        .unwrap();
    assert_eq!(storage.list_onenote_notebooks().unwrap().len(), 2);
    assert_eq!(storage.list_onenote_sections(None).unwrap().len(), 2);
    assert_eq!(
        storage
            .search_onenote_pages("Gamma Orphaned", None, 10)
            .unwrap()
            .len(),
        1
    );

    // Reconcile hierarchy down to 1 notebook and 1 section -> prunes nb-2, sec-2, and p-3 (+ FTS)
    storage
        .reconcile_onenote_hierarchy(&[nb1], &[], &[sec1], true)
        .unwrap();
    assert_eq!(storage.list_onenote_notebooks().unwrap().len(), 1);
    assert_eq!(storage.list_onenote_notebooks().unwrap()[0].id, "nb-1");
    assert_eq!(storage.list_onenote_sections(None).unwrap().len(), 1);
    assert_eq!(storage.list_onenote_sections(None).unwrap()[0].id, "sec-1");
    assert!(storage.list_onenote_pages("me|sec-2").unwrap().is_empty());
    assert!(storage
        .search_onenote_pages("Gamma Orphaned", None, 10)
        .unwrap()
        .is_empty());
    assert_eq!(storage.list_onenote_pages("me|sec-1").unwrap().len(), 2);

    // Reconcile section pages on sec-1 with complete list containing only p-1 -> prunes p-2 (+ FTS)
    storage
        .reconcile_onenote_section_pages("me|sec-1", &[p1], true)
        .unwrap();
    let remaining = storage.list_onenote_pages("me|sec-1").unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "p-1");
    assert!(storage
        .search_onenote_pages("Beta Removed", None, 10)
        .unwrap()
        .is_empty());
    assert_eq!(
        storage
            .search_onenote_pages("Alpha Architecture", None, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn test_search_in_sections_applies_the_limit_inside_the_given_sections() {
    let storage = Storage::open_in_memory().unwrap();
    let mut pages: Vec<OnenotePageSummary> = (0..300)
        .map(|i| {
            sample_page_summary(
                OnenoteScope::Me,
                &format!("alpha-{i:03}"),
                "sec-alpha",
                &format!("Kickoff agenda {i}"),
                i,
                "2026-11-21T09:00:00Z",
            )
        })
        .collect();
    pages.extend((0..3).map(|i| {
        sample_page_summary(
            OnenoteScope::Me,
            &format!("beta-{i}"),
            "sec-beta",
            &format!("Kickoff retro {i}"),
            i,
            "2026-11-01T09:00:00Z",
        )
    }));
    storage.upsert_onenote_pages(&pages).unwrap();

    let beta = vec!["me|sec-beta".to_string()];
    let hits = storage
        .search_onenote_pages_in_sections("kickoff", &beta, 10)
        .unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().all(|h| h.section_id == "sec-beta"));

    let both = vec!["me|sec-alpha".to_string(), "me|sec-beta".to_string()];
    assert_eq!(
        storage
            .search_onenote_pages_in_sections("kickoff", &both, 400)
            .unwrap()
            .len(),
        303
    );
    assert_eq!(
        storage
            .search_onenote_pages_in_sections("kickoff", &both, 10)
            .unwrap()
            .len(),
        10
    );
    assert!(storage
        .search_onenote_pages_in_sections("kickoff", &[], 10)
        .unwrap()
        .is_empty());
    assert!(storage
        .search_onenote_pages_in_sections("kickoff", &["me|sec-none".to_string()], 10)
        .unwrap()
        .is_empty());

    // The single-filter form keeps accepting a scoped key or a raw section ID.
    for filter in ["me|sec-beta", "sec-beta"] {
        assert_eq!(
            storage
                .search_onenote_pages("kickoff", Some(filter), 10)
                .unwrap()
                .len(),
            3
        );
    }
    assert_eq!(
        storage
            .search_onenote_pages("kickoff", None, 10)
            .unwrap()
            .len(),
        10
    );

    let mut refs = storage.list_onenote_page_section_refs().unwrap();
    refs.sort();
    assert_eq!(
        refs.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        vec!["me|sec-alpha", "me|sec-beta"]
    );
}
