-- 下载产物改为落盘存储：ts_loot 只保留文件定位，不再把整份文件塞进 BLOB。
-- 为什么需要该列：大文件下载完成后由 persist_download 接管暂存文件，
-- 读取接口按该路径流式回放，避免一次性把 GB 级内容读进内存。
ALTER TABLE ts_loot ADD COLUMN storage_path TEXT;
