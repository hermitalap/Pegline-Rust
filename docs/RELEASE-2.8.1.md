# Pegline 2.8.1 发布说明

## 2.8.1 变更

**修复拖出卡片时其他程序抢走焦点后拖拽幽灵卡在鼠标下、整个界面无响应的问题。**

- **现象。** 把截图或便签从挂绳拖给别的程序时，如果另一个程序抢走了焦点或鼠标捕获，OLE 的
  `DoDragDrop` 可能停在空消息队列上自旋，不再拿到按键松开的状态。`QueryContinueDrag`
  一直没有被要求结束拖拽，`DoDragDrop` 不返回，拖拽幽灵持续跟随光标；挂绳、托盘和右键菜单
  全部失去响应，只能强杀进程。
- **拖拽源检查物理按键。** `IDropSource::QueryContinueDrag` 在 OLE 提供的 `grfKeyState`
  之外，再用 `GetAsyncKeyState` 读取物理主鼠标键（遵循系统的左右键交换设置）；物理键已经
  松开时直接返回 `DRAGDROP_S_DROP`，不再依赖可能过期的 `grfKeyState`。
- **后台看门狗兜底。** `drag_file` 在 `DoDragDrop` 期间运行 `pegline-drag-watch` 线程，
  每 100 ms 检查一次物理主键。松开满 5 秒后，如果 UI 线程的 `hwndCapture` 仍是本进程的
  `CLIPBRDWNDCLASS` OLE 捕获窗，就向该窗投递 `WM_KEYDOWN` / `WM_KEYUP` + `VK_ESCAPE`，
  让 OLE 走自己的取消路径退出拖拽循环；`DoDragDrop` 返回后隐藏幽灵、恢复界面并回收线程。
  5 秒宽限用于避免打断正在执行慢速 `Drop()` 的合法目标。
- 逻辑记录在 `docs/DECISIONS.md` D23。

## 验证

- 现场卡死的 2.8.0 进程：`GetGUIThreadInfo` 显示 UI 线程捕获窗为本进程
  `CLIPBRDWNDCLASS`，物理左右键都为 0，UI 线程约 94% CPU 自旋在 `PeekMessage`，
  `PeglineGhost` 可见并跟随光标；向捕获窗投递 Escape 后幽灵隐藏、捕获释放、线程回到等待，
  未强杀进程即恢复。
- 新建同名 `CLIPBRDWNDCLASS` 临时捕获窗验证了看门狗在 5 秒宽限后实际发出
  `WM_KEYDOWN` / `WM_KEYUP` + `VK_ESCAPE`。
- 231 个 lib 测试 + 1 个 main 测试通过；`cargo clippy --all-targets -- -D warnings` 与
  `cargo fmt --check` 干净。
- `cargo build --release` 成功；`pegline.exe` 1,914,880 B，`FileVersion` /
  `ProductVersion` 均为 2.8.1.0（2.8.0 本地构建为 1,893,376 B）。

## 已知限制

- 看门狗只在 OLE 仍持有本进程 `CLIPBRDWNDCLASS` 捕获窗时工作；如果捕获已被其他程序接管，
  不会向别人的窗口投递按键。
- 松键后最多等待约 5 秒恢复；正常的拖放仍按原有速度立即结束。

## 安装

1. 在本页 Release 资产中下载 **`pegline.exe`**（单文件，无需解压）。
2. 把它放到任意目录，双击运行；程序从托盘启动。
3. 用 **Win+Shift+S**（或 **PrtScn**）截图，截图会挂到屏幕顶部的晾衣绳上。

设置、便签和线序保存在 `%APPDATA%\Pegline` 与 `%LOCALAPPDATA%\Pegline`。
