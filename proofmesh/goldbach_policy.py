"""Exchange the gateway's public candidate pool and the administrator's desired policy."""

import json
import re

from .local_config import StaleSetting, write_private_json


def sidecar(db, name):
    return db.path.with_name(db.path.name + ".goldbach-" + name + ".json")


def read_json(path, default):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return default


def publish_pool(db, limit, ids):
    if not db.path:
        return
    path = sidecar(db, "pool")
    pool = {"focus_limit": limit, "ids": ids}
    if read_json(path, None) != pool:
        with db.transaction():
            write_private_json(path, pool)


def snapshot(db, default_limit=3):
    pool = read_json(sidecar(db, "pool"), None) if db.path else None
    default = dict(enabled=True, focus_limit=pool["focus_limit"] if pool else default_limit, mode="auto", task_ids=[])
    saved = read_json(sidecar(db, "policy"), {}) if db.path else {}
    return dict(editable=db.path is not None, registered=pool is not None, candidates=pool["ids"] if pool else [],
                default=default, value={**default, **saved}, overridden=bool(saved))


def update(db, expected, value):
    if not db.path:
        raise ValueError("持久化攻关配置需要文件数据库")
    with db.transaction():
        current = snapshot(db)
        if expected != current["value"]:
            raise StaleSetting("攻关配置已更新，请重新载入后再保存")
        if value is None:
            changes = {}
        else:
            if not isinstance(value, dict) or value.keys() != current["default"].keys():
                raise ValueError("请提供完整的攻关配置")
            if type(value["enabled"]) is not bool or value["mode"] not in ("auto", "manual"):
                raise ValueError("无效的攻关开关或选题方式")
            if type(value["focus_limit"]) is not int or not 1 <= value["focus_limit"] <= 100:
                raise ValueError("同时攻关题数应为 1 到 100 的整数")
            ids = value["task_ids"]
            if (not isinstance(ids, list) or not all(isinstance(i, str) for i in ids)
                    or len(ids) != len(set(ids))):
                raise ValueError("请填写不重复的候选题号")
            if not current["registered"] and any(not re.fullmatch(r"L-[a-z0-9]+(?:-[a-z0-9]+)*", i) for i in ids):
                raise ValueError("请填写有效的 Goldbach 题号")
            if current["registered"] and set(ids).difference(current["value"]["task_ids"], current["candidates"]):
                raise ValueError("请选择候选池内的题号，每题只填一次")
            if value["enabled"] and value["mode"] == "manual" and not ids:
                raise ValueError("启用手动选题时请至少选择一道题")
            changes = value
        write_private_json(sidecar(db, "policy"), changes)
        return {"key": "goldbach_focus", "value": {**current["default"], **changes}}
