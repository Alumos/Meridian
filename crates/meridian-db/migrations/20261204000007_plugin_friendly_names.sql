-- 0007: 内置插件默认实例改用面向用户的名称（仅改动仍保留旧默认名的行）

UPDATE plugin_instances
SET display_name = '资源搜索', updated_at = now()
WHERE instance_slug = 'official-search-demo-default'
  AND display_name = '官方资源索引示例';

UPDATE plugin_instances
SET display_name = '消息通知', updated_at = now()
WHERE instance_slug = 'official-notifier-demo-default'
  AND display_name = '官方消息通知示例';
