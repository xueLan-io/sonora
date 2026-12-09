@echo off
rem 调试升级一键流程：编译 → 生成干净便携包 → 迁数据 → 滚动单备份 → 清理旧版本 → 出规范更新包。
rem 只保留一个最新备份和一个在用包；更新包带 dev 标志，允许同版本重装，版本号取源码真实版本。
rem 参数：--no-build 不重新编译 / --start 结束启动新版 / --no-version-check 跳过库校验
chcp 65001 >nul
setlocal
cd /d "%~dp0.."
python "%~dp0dev-update.py" %*
endlocal
