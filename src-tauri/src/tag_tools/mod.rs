//! 标签写入的安全内核：本地来源发现/严格解码（source）与复制-校验-备份
//! 写入（storage）。供批量补全内嵌、单曲标签编辑与歌词/封面缓存写入共用。

pub(crate) mod source;
pub(crate) mod storage;
