//! 对着真的 git 和临时仓库跑的测试（需要有 git 命令；没有就跳过）
use std::path::Path;

use super::*;

fn has_git() -> bool {
    std::process::Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn write(p: &Path, text: &str) {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

/// 建一个临时仓库：初始化、设好身份（不碰用户的全局配置）
async fn repo(dir: &Path) -> Git {
    cmd::init(dir).await.unwrap();
    let g = Git::at(dir);
    g.raw(&["config", "user.name", "Qimen Test"]).await.unwrap().expect_ok().unwrap();
    g.raw(&["config", "user.email", "test@example.com"]).await.unwrap().expect_ok().unwrap();
    g.raw(&["config", "commit.gpgsign", "false"]).await.unwrap().expect_ok().unwrap();
    g
}

async fn commit_all(g: &Git, msg: &str) -> String {
    g.raw(&["add", "-A"]).await.unwrap().expect_ok().unwrap();
    g.commit(msg, false, false).await.unwrap()
}

#[tokio::test]
async fn status_stage_commit_log_show_and_file_diff() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;

    // 空仓库
    let s = g.status().await.unwrap();
    assert_eq!(s.head, None);
    assert!(s.branch.is_some());
    assert!(s.files.is_empty());

    write(&tmp.path().join("a.txt"), "one\ntwo\n");
    let s = g.status().await.unwrap();
    assert_eq!(s.files.len(), 1);
    assert!(s.files[0].untracked);
    let d = g.diff_file("a.txt", false, true).await.unwrap();
    assert!(d.new_file);
    assert_eq!(d.added, 2);
    assert_eq!(d.hunks.len(), 1);

    // 没跟踪的文件也能暂存
    g.stage(&["a.txt".into()]).await.unwrap();
    let s = g.status().await.unwrap();
    assert_eq!(s.files[0].staged.as_deref(), Some("A"));
    assert!(!s.files[0].untracked);
    let d = g.diff_file("a.txt", true, false).await.unwrap();
    assert_eq!(d.status, "A");
    assert_eq!(d.added, 2);

    // 空仓库里取消暂存
    g.unstage(&["a.txt".into()]).await.unwrap();
    let s = g.status().await.unwrap();
    assert!(s.files[0].untracked);

    let first = commit_all(&g, "第一次提交\n\n正文").await;
    assert_eq!(first.len(), 40);
    assert_eq!(g.last_message().await.unwrap(), "第一次提交\n\n正文");

    // 改一行再提交
    write(&tmp.path().join("a.txt"), "one\nTWO\n");
    let s = g.status().await.unwrap();
    assert_eq!(s.files[0].worktree.as_deref(), Some("M"));
    let d = g.diff_file("a.txt", false, false).await.unwrap();
    assert_eq!((d.added, d.deleted), (1, 1));
    let second = commit_all(&g, "第二次提交").await;

    // 历史
    let log = g.log(None, 0, 10, None, None).await.unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].hash, second);
    assert_eq!(log[0].subject, "第二次提交");
    assert_eq!(log[1].hash, first);
    // 搜索
    let hit = g.log(None, 0, 10, Some("第一次"), None).await.unwrap();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].hash, first);
    // 只看某个文件的历史
    let p = g.log(None, 0, 10, None, Some("a.txt")).await.unwrap();
    assert_eq!(p.len(), 2);

    // 提交详情 + 单个文件的差异（根提交也要有）
    let det = g.show(&second).await.unwrap();
    assert_eq!(det.commit.hash, second);
    assert_eq!(det.files.len(), 1);
    assert_eq!(det.files[0].path, "a.txt");
    let dd = g.commit_file_diff(&second, "a.txt").await.unwrap();
    assert_eq!((dd.added, dd.deleted), (1, 1));
    let root = g.show(&first).await.unwrap();
    assert_eq!(root.files.len(), 1);
    assert_eq!(root.files[0].added, Some(2));
    let rd = g.commit_file_diff(&first, "a.txt").await.unwrap();
    assert_eq!(rd.status, "A");

    // 身份
    let id = g.identity().await.unwrap();
    assert_eq!(id.name.as_deref(), Some("Qimen Test"));
    assert_eq!(id.email.as_deref(), Some("test@example.com"));
}

#[tokio::test]
async fn discard_unstage_patch_and_stash() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;
    write(&tmp.path().join("keep.txt"), "v1\n");
    commit_all(&g, "init").await;

    // 丢弃改动：改过的那一行回到原样
    write(&tmp.path().join("keep.txt"), "v2\n");
    write(&tmp.path().join("new.txt"), "临时\n");
    let s = g.status().await.unwrap();
    assert_eq!(s.files.len(), 2);
    g.discard(&["keep.txt".into(), "new.txt".into()]).await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp.path().join("keep.txt")).unwrap(), "v1\n");
    assert!(!tmp.path().join("new.txt").exists());

    // 只暂存一段改动（第二段补丁）：两处相隔很远 → 两个 hunk
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!("line {i}\n"));
    }
    write(&tmp.path().join("big.txt"), &text);
    commit_all(&g, "big").await;
    let mut lines: Vec<&str> = text.lines().collect();
    lines[1] = "LINE 1";
    lines[38] = "LINE 38";
    write(&tmp.path().join("big.txt"), &(lines.join("\n") + "\n"));
    let d = g.diff_file("big.txt", false, false).await.unwrap();
    assert_eq!(d.hunks.len(), 2);
    let patch = parse::build_patch(&d, &[0]).unwrap();
    g.apply_patch(&patch, "stage").await.unwrap();
    let s = g.status().await.unwrap();
    let big = s.files.iter().find(|f| f.path == "big.txt").unwrap();
    assert_eq!(big.staged.as_deref(), Some("M"));
    assert_eq!(big.worktree.as_deref(), Some("M"));
    // 已经暂存的那一段，取消暂存之后工作区还在
    g.apply_patch(&patch, "unstage").await.unwrap();
    let s = g.status().await.unwrap();
    assert_eq!(s.files.iter().find(|f| f.path == "big.txt").unwrap().staged, None);
    // 丢弃整个文件的改动
    g.discard(&["big.txt".into()]).await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp.path().join("big.txt")).unwrap(), text);

    // stash
    write(&tmp.path().join("keep.txt"), "v3\n");
    write(&tmp.path().join("new2.txt"), "也没跟踪\n");
    g.stash_save(Some("我的临时改动"), true).await.unwrap();
    let st = g.stashes().await.unwrap();
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].index, 0);
    assert!(st[0].message.contains("我的临时改动"));
    assert_eq!(std::fs::read_to_string(tmp.path().join("keep.txt")).unwrap(), "v1\n");
    assert!(!tmp.path().join("new2.txt").exists());
    // 没有改动时藏不起来
    let e = g.stash_save(None, false).await.unwrap_err();
    assert!(e.to_string().contains("没有可以藏"));
    // pop 回来
    g.stash_action(0, "pop").await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp.path().join("keep.txt")).unwrap(), "v3\n");
    assert!(g.stashes().await.unwrap().is_empty());
    g.discard(&["keep.txt".into(), "new2.txt".into()]).await.unwrap();
}

#[tokio::test]
async fn branches_tags_remotes_and_operations() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;
    write(&tmp.path().join("f.txt"), "x\n");
    commit_all(&g, "init").await;
    let main = g.status().await.unwrap().branch.unwrap();

    g.branch_create("feature", Some(&main), true).await.unwrap();
    let s = g.status().await.unwrap();
    assert_eq!(s.branch.as_deref(), Some("feature"));
    let b = g.branches().await.unwrap();
    assert_eq!(b.local.len(), 2);
    assert_eq!(b.local[0].short, "feature");
    assert!(b.local[0].current);

    // 重名 / 不合规的名字
    let e = g.branch_create("feature", None, false).await.unwrap_err();
    assert!(e.to_string().contains("已经有"));
    let e = g.branch_create("bad name", None, false).await.unwrap_err();
    assert!(e.to_string().contains("不符合"));

    g.branch_rename("feature", "topic").await.unwrap();
    write(&tmp.path().join("t.txt"), "t\n");
    commit_all(&g, "topic 上的改动").await;
    g.checkout(&main, None).await.unwrap();
    assert_eq!(g.status().await.unwrap().branch.as_deref(), Some(main.as_str()));
    // 没合并的分支删不掉，强制可以
    let e = g.branch_delete("topic", false).await.unwrap_err();
    assert!(e.to_string().contains("没有完全合并") || e.to_string().contains("not fully merged") || e.to_string().contains("未合并"));
    g.branch_delete("topic", true).await.unwrap();
    assert_eq!(g.branches().await.unwrap().local.len(), 1);

    // 合并（快进）
    g.branch_create("ff", Some(&main), true).await.unwrap();
    write(&tmp.path().join("n.txt"), "n\n");
    commit_all(&g, "on ff").await;
    g.checkout(&main, None).await.unwrap();
    g.merge("ff").await.unwrap();
    assert_eq!(g.log(None, 0, 10, None, None).await.unwrap().len(), 2);

    // 标签
    g.tag_create("v1.0", None, Some("第一个版本")).await.unwrap();
    g.tag_create("light", None, None).await.unwrap();
    let b = g.branches().await.unwrap();
    assert_eq!(b.tags.len(), 2);
    g.tag_delete("light").await.unwrap();
    assert_eq!(g.branches().await.unwrap().tags.len(), 1);

    // 远程（不联网，只改配置）
    g.remote_set("origin", "https://example.com/none/x.git", true).await.unwrap();
    let rs = g.remotes().await.unwrap();
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].name, "origin");
    assert_eq!(rs[0].url, "https://example.com/none/x.git");
    g.remote_set("origin", "https://example.com/y.git", false).await.unwrap();
    assert_eq!(g.remotes().await.unwrap()[0].url, "https://example.com/y.git");
    g.remote_remove("origin").await.unwrap();
    assert!(g.remotes().await.unwrap().is_empty());

    // 没有进行中的操作时，继续 / 中止说清楚
    let e = g.operation("abort").await.unwrap_err();
    assert!(e.to_string().contains("没有进行中"));
}

#[tokio::test]
async fn checkout_remote_branch_and_revert_cherry_pick() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;
    write(&tmp.path().join("a.txt"), "1\n");
    let c1 = commit_all(&g, "one").await;
    write(&tmp.path().join("a.txt"), "2\n");
    let c2 = commit_all(&g, "two").await;
    let main = g.status().await.unwrap().branch.unwrap();

    // 还原一次提交（产生一次新提交，内容回到上一版）
    g.revert(&c2).await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(), "1\n");
    // 拣选：把 two 再拣回来
    g.cherry_pick(&c2).await.unwrap();
    assert_eq!(std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(), "2\n");
    assert_eq!(g.log(None, 0, 10, None, None).await.unwrap().len(), 4);

    // 软重置回第一次提交：改动还在暂存区
    g.reset(&c1, "soft").await.unwrap();
    let s = g.status().await.unwrap();
    assert_eq!(s.head.as_deref(), Some(c1.as_str()));
    assert!(!s.files.is_empty());
    g.reset(&c1, "hard").await.unwrap();
    assert!(g.status().await.unwrap().files.is_empty());

    // 远程分支：本地没有同名分支时，checkout origin/xxx 会建一个跟踪它的本地分支
    g.remote_set("origin", "https://example.com/none/x.git", true).await.unwrap();
    g.raw(&["update-ref", "refs/remotes/origin/remote-only", &c1]).await.unwrap().expect_ok().unwrap();
    g.checkout("origin/remote-only", None).await.unwrap();
    assert_eq!(g.status().await.unwrap().branch.as_deref(), Some("remote-only"));
    let b = g.branches().await.unwrap();
    let rb = b.local.iter().find(|x| x.short == "remote-only").unwrap();
    assert_eq!(rb.upstream.as_deref(), Some("origin/remote-only"));
    assert!(b.remote.iter().any(|x| x.short == "origin/remote-only"));
    let _ = main;
}

#[tokio::test]
async fn ignore_identity_and_scan() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;
    write(&tmp.path().join("a.txt"), "x\n");
    commit_all(&g, "init").await;
    g.ignore_add("target/").await.unwrap();
    g.ignore_add("target/").await.unwrap(); // 重复的不再写一遍
    let ig = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
    assert_eq!(ig.matches("target/").count(), 1);
    let e = g.ignore_add("a\nb").await.unwrap_err();
    assert!(e.to_string().contains("不能换行"));

    // 只改这个仓库的身份
    g.identity_set("别人", "other@example.com", false).await.unwrap();
    let id = g.identity().await.unwrap();
    assert_eq!(id.name.as_deref(), Some("别人"));
    assert_eq!(id.email.as_deref(), Some("other@example.com"));

    // 扫目录：找到两个仓库，跳过 node_modules 和点开头的
    let root = tmp.path().join("scan");
    for d in ["one", "two"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        cmd::init(&root.join(d)).await.unwrap();
    }
    std::fs::create_dir_all(root.join("node_modules/x/.git")).unwrap();
    std::fs::create_dir_all(root.join(".hidden/.git")).unwrap();
    std::fs::create_dir_all(root.join("plain/sub")).unwrap();
    let found = scan_repos(&root, 4, 200);
    let names: Vec<String> = found.iter().map(|p| Path::new(p).file_name().unwrap().to_string_lossy().to_string()).collect();
    assert_eq!(names, vec!["one".to_string(), "two".to_string()]);

    // 深层的不超过深度限制
    let deep = root.join("l1/l2/l3/l4/l5");
    std::fs::create_dir_all(&deep).unwrap();
    cmd::init(&deep).await.unwrap();
    assert!(!scan_repos(&root, 4, 200).iter().any(|p| p.ends_with("l5")));
}

#[tokio::test]
async fn manager_keeps_the_list_and_dedupes() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let r1 = tmp.path().join("r1");
    std::fs::create_dir_all(&r1).unwrap();
    cmd::init(&r1).await.unwrap();

    let file = tmp.path().join("git-repos.json");
    let mgr = GitManager::new(file.clone());
    let e1 = mgr.add(&r1.to_string_lossy()).await.unwrap();
    // 同一个仓库再来一次：还是同一条
    std::fs::create_dir_all(r1.join("sub")).unwrap();
    let e2 = mgr.add(&r1.join("sub").to_string_lossy()).await.unwrap();
    assert_eq!(e1.id, e2.id);
    assert_eq!(mgr.list().unwrap().len(), 1);
    // 存盘了：重新读得回来
    let again = GitManager::new(file);
    assert_eq!(again.list().unwrap().len(), 1);
    assert_eq!(again.list().unwrap()[0].path, e1.path);

    // 置顶、改名、去掉（每次都另起一个 manager 读盘，确认真的存下来了）
    mgr.update(&e1.id, Some("我的仓库".into()), Some(true), false).unwrap();
    let after = GitManager::new(tmp.path().join("git-repos.json"));
    assert_eq!(after.list().unwrap()[0].name, "我的仓库");
    assert!(after.list().unwrap()[0].pinned);
    mgr.remove(&e1.id).unwrap();
    assert!(GitManager::new(tmp.path().join("git-repos.json")).list().unwrap().is_empty());
    // 去掉只是从列表里移走，磁盘上的还在
    assert!(r1.join(".git").exists());

    // 不是仓库的文件夹
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let e = mgr.add(&plain.to_string_lossy()).await.unwrap_err();
    assert!(e.to_string().contains("不是 Git 仓库"));
    // 文件夹没了
    let e = mgr.path_of("nope").unwrap_err();
    assert!(e.to_string().contains("不在列表里"));
}

#[tokio::test]
async fn friendly_errors_and_version() {
    if !has_git() {
        eprintln!("没有 git，跳过");
        return;
    }
    assert!(cmd::version().await.unwrap().starts_with("git version"));
    let tmp = tempfile::tempdir().unwrap();
    let g = repo(tmp.path()).await;
    // 切到不存在的分支
    let e = g.checkout("nope", None).await.unwrap_err();
    assert!(e.to_string().contains("no branch") || e.to_string().contains("没有") || e.to_string().contains("did not match"));
    // 空仓库提交
    let e = g.commit("   ", false, false).await.unwrap_err();
    assert!(e.to_string().contains("提交说明不能是空的"));
    // 什么都不提交
    let e = g.commit("试试", false, false).await.unwrap_err();
    assert!(e.to_string().contains("没有要提交的改动"));
    // 以 - 开头的分支名不会当成选项
    let e = g.checkout("--force", None).await.unwrap_err();
    assert!(e.to_string().contains("不对"));
    // 不是仓库的目录（另起一个，别在刚才那个仓库里面）
    let plain = tempfile::tempdir().unwrap();
    let e = Git::at(plain.path()).toplevel().await;
    assert!(e.is_err());
}
