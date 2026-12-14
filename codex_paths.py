import os
from pathlib import Path

HOME = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex"))
DAEMON_SOCKET = HOME / "app-server-control/app-server-control.sock"
# 实时速率服务按 CODEX_HOME 共享，同一 Codex 目录下的所有状态栏进程连接同一个服务。
RUN = HOME / "statusline-rate"
SERVICE_SOCKET = RUN / "rate.sock"
SERVICE_LOCK = RUN / "service.lock"
SERVICE_LOG = RUN / "service.log"
