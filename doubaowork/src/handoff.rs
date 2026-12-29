//! 豆包工作「项目交接」：把本机工作目录、会话记忆和关键上下文整理成一个
//! 给目标账号豆包 Agent 阅读的 Markdown 文件，由基座把提示词写入剪贴板并切号。
//!
//! 豆包工作的云端项目/会话按账号隔离，本地 IndexedDB 只是缓存；这里不改任何
//! 客户端数据库，只读本机工作目录与 Agent 会话文件：
//! * `~/Doubao/chats/<日期>/<项目>`：真实工作目录（项目文件原地引用，不复制）；
//! * `~/Library/Application Support/Doubao/Default/.doubao/agent_mode/workspace/.sessions/<会话>`：
//!   `memory/MEMORY.md`、`board.md`、`agents/*/system/assignment.md`（历次用户需求）与
//!   `trajectory.jsonl`（只摘录最终回复，不导出完整执行轨迹）。

use sdk::{json, Error, Result, Value};
use switchdock_plugin_sdk as sdk;
use std::collections::BTreeSet;

const CHATS_DIR: &str = "~/Doubao/chats";
const SESSIONS_DIR: &str =
    "~/Library/Application Support/Doubao/Default/.doubao/agent_mode/workspace/.sessions";
const HANDOFF_DIR: &str = "~/Library/Application Support/SwitchDock/handoff";

/// 大轨迹只用于定位工作目录，不做 JSON 逐行解析，避免一次交接卡住或耗尽 WASM 指令预算。
const MAX_TRAJECTORY_PARSE_BYTES: u64 = 6 * 1024 * 1024;
/// 读取轨迹定位工作目录的上限；更大的轨迹跳过，不影响同项目其他会话。
const MAX_TRAJECTORY_READ_BYTES: u64 = 24 * 1024 * 1024;

#[derive(Clone, Debug)]
struct ProjectEntry {
    workspace: String,
    folder: String,
    name: String,
    updated_at: i64,
    file_count: usize,
    entries: Vec<String>,
}

#[derive(Clone, Debug)]
struct SessionEntry {
    id: String,
    workspace: String,
    title: String,
    updated_at: i64,
    assignment: String,
    board: String,
    memory: String,
    replies: Vec<String>,
    /// 截断前的原始需求文本长度与非空需求条数，用于列表页展示提示与预估大小。
    assignment_chars: usize,
    requirement_count: usize,
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or("").trim().to_string()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push_str("\n…（内容较长，已截断）");
    out
}

fn clip_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn read_text_limited(path: &str, max_bytes: u64) -> String {
    match sdk::fs_stat(path) {
        Ok(Some(stat)) => {
            let size = stat["size"].as_u64().unwrap_or(0);
            if size > max_bytes {
                return String::new();
            }
        }
        _ => return String::new(),
    }
    sdk::fs_read_text(path).ok().flatten().unwrap_or_default()
}

fn beijing_parts(now_ms: i64) -> (String, String) {
    let shifted = now_ms.saturating_add(8 * 3_600_000);
    let days = shifted.div_euclid(86_400_000);
    let ms_of_day = shifted.rem_euclid(86_400_000);
    let total_seconds = ms_of_day / 1000;
    let hour = total_seconds / 3600;
    let minute = (total_seconds % 3600) / 60;
    let second = total_seconds % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{hour:02}:{minute:02}:{second:02}"),
    )
}

fn entry_is_dir(entry: &Value) -> bool {
    entry["isDir"].as_bool().unwrap_or(false)
}

fn entry_name(entry: &Value) -> String {
    entry["name"].as_str().unwrap_or("").to_string()
}

fn scan_projects() -> Vec<ProjectEntry> {
    let chats_root = sdk::expand(CHATS_DIR);
    let mut projects = Vec::new();
    let dates = match sdk::fs_list(&chats_root) {
        Ok(entries) => entries,
        Err(_) => return projects,
    };
    for date in dates.iter().filter(|entry| entry_is_dir(entry)) {
        let date_name = entry_name(date);
        if date_name.is_empty() || date_name.starts_with('.') {
            continue;
        }
        let date_path = format!("{chats_root}/{date_name}");
        let children = sdk::fs_list(&date_path).unwrap_or_default();
        for child in children.iter().filter(|entry| entry_is_dir(entry)) {
            let name = entry_name(child);
            if name.is_empty() || name.starts_with('.') {
                continue;
            }
            let workspace = format!("{date_path}/{name}");
            let updated_at = child["mtimeMs"].as_i64().unwrap_or(0);
            let children_entries = sdk::fs_list(&workspace).unwrap_or_default();
            let mut entries: Vec<String> = children_entries
                .iter()
                .filter(|entry| !entry_name(entry).starts_with('.'))
                .map(|entry| {
                    let entry_name = entry_name(entry);
                    if entry_is_dir(entry) {
                        format!("{entry_name}/")
                    } else {
                        entry_name
                    }
                })
                .collect();
            entries.sort();
            let file_count = entries.len();
            entries.truncate(6);
            let folder = format!("{date_name}/{name}");
            projects.push(ProjectEntry {
                workspace,
                folder: folder.clone(),
                name: folder,
                updated_at,
                file_count,
                entries,
            });
        }
    }
    projects.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    projects.truncate(200);
    projects
}

/// 在文本里找本机工作目录（`~/Doubao/chats/...` 或展开后的绝对路径），并确认目录仍存在。
fn find_workspace(text: &str, chats_root: &str) -> Option<String> {
    let candidates = [chats_root.to_string(), CHATS_DIR.to_string()];
    for candidate in candidates {
        let mut rest = text;
        while let Some(pos) = rest.find(&candidate) {
            let slice = &rest[pos..];
            let end = slice
                .char_indices()
                .find(|(_, ch)| {
                    ch.is_whitespace()
                        || matches!(
                            ch,
                            '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | '<' | '>'
                        )
                })
                .map(|(index, _)| index)
                .unwrap_or(slice.len());
            let raw = slice[..end].trim_end_matches(|ch: char| {
                matches!(ch, '.' | ':' | '/' | '\\')
            });
            if raw.len() > candidate.len() {
                let expanded = sdk::expand(raw);
                let is_dir = sdk::fs_stat(&expanded)
                    .ok()
                    .flatten()
                    .and_then(|stat| stat["isDir"].as_bool())
                    .unwrap_or(false);
                if is_dir {
                    return Some(expanded);
                }
            }
            rest = &slice[candidate.len().min(slice.len())..];
        }
    }
    None
}

fn extract_title(assignment: &str, session_id: &str) -> String {
    let mut lines = assignment.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("## [") {
            for next in lines.by_ref() {
                let trimmed = next.trim();
                if !trimmed.is_empty() {
                    return clip_chars(trimmed, 220).replace('\n', " ");
                }
            }
        }
    }
    let short: String = session_id.chars().take(8).collect();
    format!("会话 {short}")
}

fn requirement_count(assignment: &str) -> usize {
    let count = assignment
        .lines()
        .filter(|line| line.trim_start().starts_with("## ["))
        .count();
    if count > 0 { count } else if assignment.trim().is_empty() { 0 } else { 1 }
}

fn assistant_final_replies(trajectory: &str, max_items: usize) -> Vec<String> {
    let mut replies = Vec::new();
    for line in trajectory.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("{\"role\":\"assistant\"") || !trimmed.contains("\"content\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if value.get("tool_calls").is_some() {
            continue;
        }
        if let Some(content) = value["content"].as_str() {
            let cleaned = content.trim();
            if !cleaned.is_empty() {
                replies.push(truncate_chars(cleaned, 900));
            }
        }
    }
    if replies.len() > max_items {
        replies.split_off(replies.len() - max_items)
    } else {
        replies
    }
}

fn scan_sessions() -> Vec<SessionEntry> {
    let sessions_root = sdk::expand(SESSIONS_DIR);
    let chats_root = sdk::expand(CHATS_DIR);
    let mut sessions = Vec::new();
    let dirs = match sdk::fs_list(&sessions_root) {
        Ok(entries) => entries,
        Err(_) => return sessions,
    };
    for entry in dirs.iter().filter(|entry| entry_is_dir(entry)) {
        let session_id = entry_name(entry);
        if session_id.is_empty() || session_id.starts_with('.') {
            continue;
        }
        let session_dir = format!("{sessions_root}/{session_id}");
        let mut assignment = String::new();
        let mut trajectory_path = String::new();
        let agents_root = format!("{session_dir}/agents");
        let mut agent_dirs = sdk::fs_list(&agents_root).unwrap_or_default();
        agent_dirs.sort_by_key(|item| entry_name(item));
        for agent in agent_dirs.iter().filter(|item| entry_is_dir(item)) {
            let system_dir = format!("{agents_root}/{}/system", entry_name(agent));
            let candidate_assignment = format!("{system_dir}/assignment.md");
            let candidate_trajectory = format!("{system_dir}/trajectory.jsonl");
            if sdk::fs_exists(&candidate_assignment) {
                assignment = read_text_limited(&candidate_assignment, 128 * 1024);
                trajectory_path = candidate_trajectory;
                break;
            }
            if trajectory_path.is_empty() && sdk::fs_exists(&candidate_trajectory) {
                trajectory_path = candidate_trajectory;
            }
        }
        let board = read_text_limited(&format!("{session_dir}/board.md"), 32 * 1024);
        let memory = read_text_limited(&format!("{session_dir}/memory/MEMORY.md"), 64 * 1024);
        let mut workspace = find_workspace(&assignment, &chats_root)
            .or_else(|| find_workspace(&board, &chats_root));

        let mut replies = Vec::new();
        if !trajectory_path.is_empty() {
            let size = sdk::fs_stat(&trajectory_path)
                .ok()
                .flatten()
                .and_then(|stat| stat["size"].as_u64())
                .unwrap_or(0);
            let need_workspace = workspace.is_none();
            let need_replies = size > 0 && size <= MAX_TRAJECTORY_PARSE_BYTES;
            if (need_workspace && size <= MAX_TRAJECTORY_READ_BYTES) || need_replies {
                if let Some(text) = sdk::fs_read_text(&trajectory_path).ok().flatten() {
                    if workspace.is_none() {
                        workspace = find_workspace(&text, &chats_root);
                    }
                    if need_replies {
                        replies = assistant_final_replies(&text, 4);
                    }
                }
            }
        }
        // 找不到工作目录的会话（例如纯问答、没有工作区的聊天）不属于任何项目，跳过。
        let Some(workspace) = workspace else { continue };
        let updated_at = entry["mtimeMs"].as_i64().unwrap_or(0);
        let title = extract_title(&assignment, &session_id);
        let assignment_chars = assignment.chars().count();
        let requirements = requirement_count(&assignment);
        sessions.push(SessionEntry {
            id: session_id,
            workspace,
            title,
            updated_at,
            assignment: truncate_chars(&assignment, 8_000),
            board: truncate_chars(&board, 2_000),
            memory: truncate_chars(&memory, 4_000),
            replies,
            assignment_chars,
            requirement_count: requirements,
        });
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    sessions
}

fn project_label(folder: &str, sessions: &[&SessionEntry]) -> String {
    let Some(latest) = sessions.first() else {
        return folder.to_string();
    };
    let raw = latest.title.trim();
    if raw.is_empty() {
        return folder.to_string();
    }
    if raw.chars().count() > 42 {
        format!("{}…", clip_chars(raw, 42))
    } else {
        raw.to_string()
    }
}

fn doc_candidates(workspace: &str) -> Vec<(String, String)> {
    let entries = sdk::fs_list(workspace).unwrap_or_default();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for doc in ["AGENTS.md", "CLAUDE.md", "README.md"] {
        candidates.push((doc.to_string(), format!("{workspace}/{doc}")));
    }
    let mut dirs: Vec<String> = entries
        .iter()
        .filter(|entry| entry_is_dir(entry))
        .map(|entry| format!("{workspace}/{}", entry_name(entry)))
        .collect();
    dirs.sort();
    for dir in dirs {
        let dir_name = dir.rsplit('/').next().unwrap_or("").to_string();
        for doc in ["AGENTS.md", "CLAUDE.md", "README.md"] {
            candidates.push((format!("{dir_name}/{doc}"), format!("{dir}/{doc}")));
        }
    }
    candidates
}

fn project_doc_labels(workspace: &str) -> Vec<String> {
    doc_candidates(workspace)
        .into_iter()
        .filter(|(_, path)| sdk::fs_exists(path))
        .map(|(label, _)| label)
        .take(6)
        .collect()
}

fn estimated_size_kb(project: &ProjectEntry, matched: &[&SessionEntry], doc_count: usize) -> usize {
    let mut chars = 512usize;
    for session in matched {
        chars += session.assignment.chars().count().min(8_000)
            + session.board.chars().count().min(2_000)
            + session.memory.chars().count().min(4_000)
            + session.replies.iter().map(|reply| reply.chars().count().min(900)).sum::<usize>();
    }
    // 说明文件只按存在数量估算，不为了列表页把大文件全部读入内存。
    chars += doc_count * 1_000 + project.file_count.min(40) * 24;
    ((chars + 1023) / 1024).max(1)
}

fn list_warning(project: &ProjectEntry, matched: &[&SessionEntry]) -> Option<String> {
    if matched.is_empty() {
        return Some("未找到关联 Agent 会话，仅交接项目说明与文件结构".to_string());
    }
    if matched.iter().any(|session| session.assignment_chars > 6_000) {
        return Some("含较长会话，将提取最近需求与最终回复".to_string());
    }
    if project.file_count > 20 {
        return Some("项目较大，交接文件只记录路径与摘要".to_string());
    }
    None
}

fn list(params: &Value) -> Result<Value> {
    let uid = text_of(&params["uid"]);
    // 会话标题来自本机 Agent 会话的历次用户需求；用它作为项目显示名，
    // 避免只看到 new-chat-1 / new-chat-2 分不清是哪个项目。
    let sessions = scan_sessions();
    let projects: Vec<Value> = scan_projects()
        .into_iter()
        .map(|mut project| {
            let matched: Vec<&SessionEntry> = sessions
                .iter()
                .filter(|session| session.workspace == project.workspace)
                .collect();
            project.name = project_label(&project.folder, &matched);
            let doc_files = project_doc_labels(&project.workspace);
            let memory_count = matched
                .iter()
                .filter(|session| !session.memory.trim().is_empty())
                .count();
            let requirement_count: usize = matched.iter().map(|session| session.requirement_count).sum();
            let reply_count: usize = matched.iter().map(|session| session.replies.len()).sum();
            let summary = matched
                .first()
                .map(|session| clip_chars(session.title.trim(), 220))
                .unwrap_or_default();
            let warning = list_warning(&project, &matched);
            let estimated_size_kb = estimated_size_kb(&project, &matched, doc_files.len());
            json!({
                "id": project.workspace,
                "name": project.name,
                "folder": project.folder,
                "workspace": project.workspace,
                "updatedAt": project.updated_at,
                "fileCount": project.file_count,
                "sessionCount": matched.len(),
                "entries": project.entries,
                "summary": if summary.is_empty() { Value::Null } else { json!(summary) },
                "docFiles": doc_files,
                "memoryCount": memory_count,
                "requirementCount": requirement_count,
                "replyCount": reply_count,
                "estimatedSizeKB": estimated_size_kb,
                "warning": if warning.is_some() { json!(warning) } else { Value::Null },
            })
        })
        .collect();
    Ok(json!({
        "uid": uid,
        "available": true,
        "projects": projects,
    }))
}

fn project_doc_files(workspace: &str) -> String {
    let mut out = String::new();
    let entries = sdk::fs_list(workspace).unwrap_or_default();
    let names: Vec<String> = entries
        .iter()
        .filter(|entry| !entry_name(entry).starts_with('.'))
        .map(|entry| {
            let name = entry_name(entry);
            if entry_is_dir(entry) {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    if !names.is_empty() {
        out.push_str("- 顶层条目：");
        out.push_str(&truncate_chars(&names.join("、"), 800));
        out.push('\n');
    }
    // 先看项目根目录，再看一层子目录（例如 SwitchDock/AGENTS.md），最多摘录 6 份说明文件。
    let candidates = doc_candidates(workspace);
    let mut included = 0;
    for (label, path) in candidates {
        if included >= 6 {
            break;
        }
        let content = read_text_limited(&path, 256 * 1024);
        if content.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("\n#### `{label}`\n\n~~~~text\n{}\n~~~~\n", truncate_chars(content.trim(), 1_800)));
        included += 1;
    }
    out
}

fn session_markdown(session: &SessionEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("#### 会话 `{}` · {}\n\n", session.id, session.title));
    if !session.memory.trim().is_empty() {
        out.push_str(&format!(
            "**会话记忆（MEMORY.md）**\n\n~~~~text\n{}\n~~~~\n\n",
            session.memory.trim()
        ));
    }
    if !session.assignment.trim().is_empty() {
        out.push_str(&format!(
            "**历次用户需求（assignment.md）**\n\n~~~~text\n{}\n~~~~\n\n",
            session.assignment.trim()
        ));
    }
    if !session.board.trim().is_empty() {
        out.push_str(&format!(
            "**任务公告板（board.md）**\n\n~~~~text\n{}\n~~~~\n\n",
            session.board.trim()
        ));
    }
    if session.replies.is_empty() {
        out.push_str("**关键回复**：未摘录（执行轨迹较长或暂无最终回复）。\n\n");
    } else {
        out.push_str("**关键回复（最近几条最终答复）**\n\n");
        for (index, reply) in session.replies.iter().enumerate() {
            out.push_str(&format!(
                "{}. \n\n~~~~text\n{}\n~~~~\n\n",
                index + 1,
                reply
            ));
        }
    }
    out
}

fn export(params: &Value) -> Result<Value> {
    let from_uid = text_of(&params["fromUid"]);
    let to_uid = text_of(&params["toUid"]);
    let from_name = text_of(&params["fromName"]);
    let to_name = text_of(&params["toName"]);
    let from_client = text_of(&params["fromClient"]);
    let to_client = text_of(&params["toClient"]);
    let module = text_of(&params["module"]);
    let include_memory = params["includeMemory"].as_bool().unwrap_or(true);
    let keep_paths = params["keepPaths"].as_bool().unwrap_or(true);
    let requested: Vec<String> = params["projectIds"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if requested.is_empty() {
        return Err(Error::coded(
            "请先勾选至少一个要交接的项目",
            "handoff_empty",
        ));
    }
    let requested_set: BTreeSet<String> = requested.into_iter().collect();
    let projects: Vec<ProjectEntry> = scan_projects()
        .into_iter()
        .filter(|project| requested_set.contains(&project.workspace))
        .collect();
    if projects.is_empty() {
        return Err(Error::coded(
            "所选项目已不存在或工作目录已移动，请重新刷新项目列表",
            "handoff_project_missing",
        ).with_hint("确认 ~/Doubao/chats 下的项目目录仍在，然后重新打开项目交接窗口。", None));
    }
    let selected_workspaces: BTreeSet<String> = projects
        .iter()
        .map(|project| project.workspace.clone())
        .collect();
    let sessions: Vec<SessionEntry> = scan_sessions()
        .into_iter()
        .filter(|session| selected_workspaces.contains(&session.workspace))
        .collect();
    let projects: Vec<ProjectEntry> = projects
        .into_iter()
        .map(|mut project| {
            let matched: Vec<&SessionEntry> = sessions
                .iter()
                .filter(|session| session.workspace == project.workspace)
                .collect();
            project.name = project_label(&project.folder, &matched);
            project
        })
        .collect();

    let now = sdk::now();
    let (date, time) = beijing_parts(now);
    let project_names: Vec<String> = projects
        .iter()
        .map(|project| format!("{}（{}）", project.name, project.folder))
        .collect();
    let source_label = if from_client.is_empty() {
        if from_name.is_empty() { from_uid.clone() } else { from_name.clone() }
    } else {
        format!(
            "{} · {}",
            from_client,
            if from_name.is_empty() { from_uid.clone() } else { from_name.clone() }
        )
    };
    let target_client = if to_client.is_empty() { "目标客户端".to_string() } else { to_client.clone() };
    let target_label = if to_name.is_empty() { to_uid.clone() } else { to_name.clone() };
    let mut markdown = String::new();
    markdown.push_str(&format!("# 跨客户端项目交接文件 · {source_label} → {target_client}\n\n"));
    markdown.push_str(&format!("- 生成时间：{date} {time}（北京时间）\n"));
    markdown.push_str(&format!("- 来源客户端：{}\n", if from_client.is_empty() { "未知" } else { &from_client }));
    markdown.push_str(&format!("- 来源账号：{}\n", if from_name.is_empty() { from_uid.clone() } else { from_name.clone() }));
    markdown.push_str(&format!("- 目标客户端：{target_client}\n"));
    markdown.push_str(&format!("- 目标账号：{target_label}\n"));
    markdown.push_str(&format!("- 项目数量：{}\n", projects.len()));
    markdown.push_str(&format!("- 关联会话数量：{}\n", sessions.len()));
    markdown.push_str(&format!("- 包含会话记忆：{}\n", if include_memory { "是" } else { "否" }));
    markdown.push_str(&format!("- 引用原项目路径：{}\n", if keep_paths { "是（项目文件未复制，仍位于原路径）" } else { "否" }));
    markdown.push_str("- 说明：本文件由切换坞根据本机工作目录与 Agent 会话记录只读整理，不会修改任何客户端数据库，也不包含账号登录态。\n\n");
    markdown.push_str(&format!("## 给目标账号 Agent（{target_client}）的恢复指引\n\n"));
    if keep_paths {
        markdown.push_str("1. 先确认下面每个项目的本地工作目录存在；如果不存在，请直接告诉我缺失路径，不要猜测或新建到别处。\n");
        markdown.push_str("2. 阅读每个项目的说明文件和交接内容；不要删除、覆盖或重命名项目里的已有文件。\n");
        markdown.push_str("3. 在当前客户端里为每个项目建立项目/会话，工作目录指向对应路径；如果创建项目需要我在客户端里手动确认，请提示我。\n");
    } else {
        markdown.push_str("1. 本次交接没有引用原项目路径，请先向我确认每个项目的工作目录，不要猜测或新建到别处。\n");
        markdown.push_str("2. 阅读交接文件里的项目概况与上下文；不要删除、覆盖或重命名任何已有文件。\n");
        markdown.push_str("3. 在当前客户端里为每个项目建立项目/会话，并询问我需要挂载的本地目录。\n");
    }
    markdown.push_str("4. 结合「会话记忆」「历次用户需求」「关键回复」理解之前的进度和未完成事项；第一轮先给我一份恢复摘要（项目、路径、当前进度、下一步待办），不要重复已经完成的工作。\n");
    markdown.push_str("5. 这里没有云端逐字历史、附件或服务端记忆，无法还原的部分请向我确认。\n\n");

    for project in &projects {
        let project_sessions: Vec<&SessionEntry> = sessions
            .iter()
            .filter(|session| session.workspace == project.workspace)
            .collect();
        markdown.push_str("---\n\n");
        markdown.push_str(&format!("## 项目：{}（{}）\n\n", project.name, project.folder));
        if keep_paths {
            markdown.push_str(&format!("- 本地工作目录：`{}`\n", project.workspace));
        } else {
            markdown.push_str("- 本地工作目录：本次交接未引用原路径\n");
        }
        markdown.push_str(&format!(
            "- 更新时间：{}\n",
            if project.updated_at > 0 {
                let (day, clock) = beijing_parts(project.updated_at);
                format!("{day} {clock}")
            } else {
                "未知".to_string()
            }
        ));
        markdown.push_str(&format!("- 关联会话：{} 个\n\n", project_sessions.len()));
        markdown.push_str("### 项目文件\n\n");
        if !keep_paths {
            markdown.push_str("- 本次交接未引用原项目文件与目录结构，请向用户确认工作目录。\n\n");
        } else {
            let doc = project_doc_files(&project.workspace);
            if doc.trim().is_empty() {
                markdown.push_str("- 目录为空或没有可读取的说明文件。\n\n");
            } else {
                markdown.push_str(&doc);
                markdown.push('\n');
            }
        }
        markdown.push_str("### 会话记忆与上下文\n\n");
        if !include_memory {
            markdown.push_str("本次交接未包含会话记忆、历次用户需求与关键回复。\n\n");
        } else if project_sessions.is_empty() {
            markdown.push_str("未找到关联的 Agent 会话记录；请让目标账号的 Agent 直接读取本地工作目录继续。\n\n");
        } else {
            for session in project_sessions {
                markdown.push_str(&session_markdown(session));
            }
        }
    }

    let handoff_dir = sdk::expand(HANDOFF_DIR);
    let filename = if module == "cross-client" {
        format!("cross-client-{date}-{}.md", time.replace(':', ""))
    } else {
        format!("doubao-handoff-{date}-{}.md", time.replace(':', ""))
    };
    let path = format!("{handoff_dir}/{filename}");
    sdk::fs_write_bytes(&path, markdown.as_bytes(), Some(0o600)).map_err(|error| {
        Error::coded(
            format!("写入项目交接文件失败：{}", error.message),
            "handoff_write_failed",
        )
        .with_hint("确认切换坞对交接文件目录有写入权限后重试。", None)
    })?;

    let names_text = project_names.join("、");
    let prompt = format!(
        "你现在接手一个从「{source_label}」交接过来的项目，当前目标客户端是「{target_client} · {target_label}」。\n\n请先阅读这份交接文件：\n{path}\n\n它记录了项目（{names_text}）的本地工作目录、项目说明、会话记忆和历史上下文。请按文件里的「恢复指引」在当前客户端帮我恢复这些项目：确认工作目录、整理并保存项目记忆、列出未完成事项，然后先给我一份恢复摘要。不要修改源客户端的数据。"
    );
    Ok(json!({
        "exported": true,
        "path": path,
        "prompt": prompt,
        "projectCount": projects.len(),
        "sessionCount": sessions.len(),
        "generatedAt": now,
    }))
}

pub fn list_projects(params: &Value) -> Result<Value> {
    list(params)
}

pub fn export_handoff(params: &Value) -> Result<Value> {
    export(params)
}