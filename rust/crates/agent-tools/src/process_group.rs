//! 工具子进程的进程组终止（取消/超时时整组杀，孙进程不残留）。
//!
//! 背景：runtime 在取消时直接 drop 工具执行 future（join_all 批量执行），
//! 工具内部 `select!` 的取消分支根本没机会运行，只剩 `kill_on_drop`
//! 杀直接子进程，后台孙进程（如 `sh -c '(sleep 3; touch marker) & sleep 10'`）
//! 会存活并继续落盘。因此终止逻辑必须挂在 Drop 上，而不是只靠取消分支：
//!
//! - Unix：spawn 前 `process_group(0)` 让子进程成为新进程组组长
//!   （pgid == pid，不依赖外部 `setsid` 二进制，macOS/slim 镜像亦可）；
//!   [`ProcessGroupGuard`] 在 Drop 时同步 `kill -KILL -- -<pgid>` 整组。
//! - Windows：无进程组概念，Drop 时 `taskkill /PID <pid> /T /F` 杀进程树。
//! - 正常结束（子进程已被 wait 回收）后调用 [`ProcessGroupGuard::disarm`]
//!   解除，避免误杀被复用的 pgid；取消/超时分支先走
//!   [`terminate_process_group`] 的 TERM→KILL 优雅路径，再 disarm。
//!
//! 自行 `setsid` 逃逸到新会话的守护进程不在进程组覆盖范围内，这是
//! 进程组方案的固有边界。

use std::time::Duration;

/// spawn 前调用：Unix 下让子进程成为独立进程组组长（pgid == 子进程 pid）。
pub fn configure_process_group(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
    let _ = command;
}

/// 进程组守卫：未 disarm 时 Drop 即整组 SIGKILL（Unix）/ taskkill /T（Windows）。
///
/// 覆盖 future 被 drop（runtime 取消批量工具、任务 abort、panic 展开）等
/// 取消分支无法运行的路径。
pub struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    pub fn new(child_id: Option<u32>) -> Self {
        Self { pid: child_id }
    }

    /// 子进程已正常结束并回收（或已由 terminate 路径整组终止）后解除守卫。
    pub fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        let Some(pid) = self.pid else {
            return;
        };
        // 同步执行并等待信号送达：Drop 不能 await，kill/taskkill 本身很快；
        // 等待可保证 execute future 被 drop 后孙进程确实已收到 SIGKILL。
        #[cfg(unix)]
        {
            let group = format!("-{pid}");
            let status = std::process::Command::new("/bin/kill")
                .args(["-KILL", "--", &group])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if status.is_err() {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", "--", &group])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(not(any(unix, windows)))]
        let _ = pid;
    }
}

/// 取消/超时分支的优雅终止：先整组 SIGTERM，短暂等待后整组 SIGKILL，
/// 最后杀直接子进程兜底。Windows 用 taskkill /T /F 杀进程树。
pub async fn terminate_process_group(child: &mut tokio::process::Child, child_id: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = child_id {
        let group = format!("-{pid}");
        let _ = tokio::process::Command::new("/bin/kill")
            .args(["-TERM", "--", &group])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = tokio::process::Command::new("/bin/kill")
            .args(["-KILL", "--", &group])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
    #[cfg(windows)]
    if let Some(pid) = child_id {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}
