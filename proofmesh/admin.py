"""Operator-owned settings exposed through the administrator console."""

import json
import logging
import os
import re
from pathlib import Path
from tempfile import NamedTemporaryFile
from threading import Lock

from .admission import MEMBER, WORKER


# Web limits bound live adjustments. Startup flags retain their existing ranges.
GOLDBACH_MODES = {"disabled": "关闭自动认领和提交", "before_submit": "提交前再认领租约",
                  "on_progress": "拆题通过或叶子被证明时认领"}
GOLDBACH_FORMATS = {"source": "仅 Lean 源码", "kproof": "Lean 源码 + KProof（等待证书）"}
CHOICES = {"goldbach_claim_mode": GOLDBACH_MODES, "goldbach_submit_format": GOLDBACH_FORMATS}
GITHUB_LOGIN = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?")
CONTROLS = {
    "goldbach_account": ("Goldbach 提交账号", "网关上已授权的 GitHub 用户名。留空暂停自动操作。", None, None, str),
    "goldbach_claim_mode": ("Goldbach 自动认领与提交", "仅对网关已导入的主站题目生效。提交需通过整题核验。", None, None, str),
    "goldbach_submit_format": ("Goldbach 提交格式", "要求 KProof 时等待当前合并版本的证书。", None, None, str),
    "advanced_worker_overrides": ("高级 Verifier 授权", "", None, None, dict),
    "planner_priority_cap": ("Planner 优先级上限", "新建任务和调整优先级时生效", 1, 100, int),
    "max_active_leases_per_member": ("每位成员的活跃租约上限", "限制新认领，已有租约继续有效", 1, 256, int),
    "affinity_grace_seconds": ("本机验证优先窗口（秒）", "提交新草稿时为成员自己的 Worker 保留的时间", 0, 300, float),
    "max_in_flight_jobs_per_member": ("每位成员的在途作业上限", "限制新提交的远程验证作业", 1, 256, int),
    "public_live_cache_seconds": ("公开大屏缓存（秒）", "仅影响匿名快照，0 表示每次重新读取", 0, 3600, float),
}


class StaleSetting(ValueError):
    pass


def validate_value(key, value):
    if not isinstance(key, str) or key not in CONTROLS:
        raise ValueError("未知配置项")
    _, _, lower, upper, kind = CONTROLS[key]
    if kind is str:
        if not isinstance(value, str):
            raise ValueError("请输入文本")
        if key == "goldbach_account" and value and not GITHUB_LOGIN.fullmatch(value):
            raise ValueError("请输入有效的 GitHub 用户名")
        if key in CHOICES and value not in CHOICES[key]:
            raise ValueError("无效的 Goldbach 设置")
        return
    if kind is dict:
        if key == "advanced_worker_overrides":
            if not isinstance(value, dict) or any(
                not isinstance(pair, str) or not MEMBER.fullmatch(pair.partition(":")[0])
                or not WORKER.fullmatch(pair.partition(":")[2]) or type(enabled) is not bool
                for pair, enabled in value.items()
            ):
                raise ValueError("无效的高级 Verifier 授权")
        return
    if (type(value) not in (int, float) or (kind is int and type(value) is not int)
            or not lower <= value <= upper):
        raise ValueError(f"请输入 {lower} 到 {upper} 之间的" + ("整数" if kind is int else "数值"))


class AdminSettings:
    def __init__(self, server, service, path=None):
        self.server = server
        self.service = service
        self.path = Path(path) if path is not None else None
        self.lock = Lock()
        self.owners = {"planner_priority_cap": service, "max_active_leases_per_member": service,
                       "public_live_cache_seconds": server}
        if service.verifier.mode == "remote":
            self.owners.update(affinity_grace_seconds=service.verifier, max_in_flight_jobs_per_member=service.verifier)
            if service.verifier.admission_policy:
                self.owners["advanced_worker_overrides"] = service.verifier
        self.goldbach_account = ""
        self.goldbach_claim_mode = "disabled"
        self.goldbach_submit_format = "source"
        self.gateway_report = None
        self.owners.update(goldbach_account=self, goldbach_claim_mode=self, goldbach_submit_format=self)
        self.startup = {key: self.current(key) for key in self.owners}
        self.overrides = {}
        if self.path is not None:
            try:
                values = json.loads(self.path.read_text(encoding="utf-8"))
            except FileNotFoundError:
                return
            if not isinstance(values, dict):
                raise ValueError("expected a JSON object in admin settings file")
            for key, value in values.items():
                validate_value(key, value)
            for key, value in values.items():
                if key in self.owners:
                    self.apply(key, value)
            self.overrides = values

    @property
    def certificates_enabled(self):
        return getattr(self.service.verifier, "certificates", None) is not None

    def validate(self, key, value):
        validate_value(key, value)
        if key == "goldbach_submit_format" and value == "kproof" and not self.certificates_enabled:
            raise ValueError("启用验证器准入和证书队列后才能选择 KProof 提交")

    def current(self, key):
        return getattr(self.owners[key], key)

    def apply(self, key, value):
        if key == "public_live_cache_seconds":
            with self.server._public_live_lock:
                self.server.public_live_cache_seconds = value
                self.server._public_live_expires = 0
        else:
            setattr(self.owners[key], key, value)

    def snapshot(self):
        with self.lock:
            choices = CHOICES
            certificate_paused = not self.certificates_enabled and self.goldbach_submit_format == "kproof"
            if not self.certificates_enabled:
                formats = {"source": GOLDBACH_FORMATS["source"]}
                if certificate_paused:
                    formats["kproof"] = "Lean 源码 + KProof（证书队列停用，上传暂停）"
                choices = {**choices, "goldbach_submit_format": formats}
            return {
                "metacognition": self.service.metacognition_enabled,
                "persistent": self.path is not None,
                "advanced_worker_authorization": "advanced_worker_overrides" in self.owners,
                "controls": [dict(key=key, label=label, help=help_text, min=lower, max=upper,
                                  text=kind is str, choices=choices.get(key),
                                  disabled_choices=["kproof"] if key == "goldbach_submit_format" and certificate_paused else [],
                                  integer=kind is int, value=self.current(key), startup=self.startup[key],
                                  overridden=key in self.overrides)
                             for key, (label, help_text, lower, upper, kind) in CONTROLS.items()
                             if key in self.owners and key != "advanced_worker_overrides"],
                "deployment": self.deployment(),
            }

    def overview(self):
        live = self.service.get_cluster_live(host_started_at=self.server.started_at, public=True)
        online = live["online"]
        metrics = {
            "runtime": live["runtime"], "outcomes": live["outcomes"], "alerts": live["alerts"],
            "online": {"total_nodes": online["total_nodes"], "role_counts": online["role_counts"], "planners": online["planners"]["count"],
                       "provers": online["provers"]["count"], "verifiers": online["verifiers"]},
        }
        if self.service.verifier.mode == "remote":
            fields = ("worker_id", "status", "trusted", "active_jobs", "max_concurrency", "worker_version")
            metrics["workers"] = [
                {key: worker[key] for key in fields}
                for worker in live["leaderboards"]["verifiers"]
            ]
            if self.service.verifier.admission_policy:
                status = self.service.verifier.advanced_worker_status()
                for worker in metrics["workers"]:
                    worker.update(status.get(worker["worker_id"], {}))
        else:
            metrics["local_concurrency"] = self.service.verifier.max_concurrency
        return {"gateway": self.gateway_report, "config": self.snapshot(), "live": self.server.redact_public_metadata(metrics)}

    def deployment(self):
        s, service = self.server, self.service
        v = service.verifier
        raw_attempts = os.getenv("PROOFMESH_DEFAULT_MAX_VERIFY_ATTEMPTS")
        try:
            attempts = int(raw_attempts) if raw_attempts is not None else None
        except ValueError:
            attempts = 0
        attempts = "未设置" if attempts is None else attempts if 1 <= attempts <= 10000 else "无效"
        rows = [
            ("监听地址", s.server_address[0], "--host"),
            ("监听端口", s.server_port, "--port"),
            ("可信代理层数", s.trust_proxy_hops, "--trust-proxy-hops"),
            ("可信浏览器来源数", len(s.origins), "PROOFMESH_ORIGIN"),
            ("静态身份数（含 Host 令牌）", len(s.credentials), "--tokens-file / --token"),
            ("匿名大屏", s.public_dashboard, "--public-dashboard"),
            ("Agent 审批重拆", s.allow_agent_approve_replan, "--allow-agent-approve-replan"),
            ("Planner 元认知监控", service.metacognition_enabled, "--metacognition"),
            ("具名新课题默认开启协同探索", service.exploration_by_default, "--exploration-by-default"),
            ("模型分级覆盖条数", len(service.tier_overrides), "--model-tiers-file"),
            ("默认草稿验证次数", attempts, "PROOFMESH_DEFAULT_MAX_VERIFY_ATTEMPTS"),
            ("节点租约（秒）", service.db.lease_ttl, "--lease-ttl"),
            ("验证模式", v.mode, "--verifier-mode"),
            ("验证后端", v.backend, "--verifier-backend"),
            ("L1 超时（秒）", v.l1_timeout, "--l1-timeout"),
            ("L2 超时（秒）", v.l2_timeout, "--l2-timeout"),
            ("L2 已配置", bool(v.l2_image), "--remote-l2" if v.mode == "remote" else "--l2-image"),
        ]
        if v.mode == "remote":
            rows.extend([
                ("验证作业租约（秒）", v.job_lease_ttl, "--job-lease-ttl"),
                ("Worker 心跳过期（秒）", v.worker_stale_seconds, "RemoteVerifier.worker_stale_seconds"),
            ])
        else:
            rows.extend([
                ("本机编译并发", v.max_concurrency, "--max-concurrent-checks"),
                ("生效的 L1 沙箱", v.active_sandbox, "--l1-sandbox"),
                ("允许脱离沙箱", v.unsafe_host_l1, "--unsafe-host-l1"),
                ("L1 内存上限", v.l1_memory_limit, "--l1-memory-limit"),
                ("L1 CPU / PID 上限", f"{v.l1_cpus} / {v.l1_pids_limit}", "Verifier.l1_cpus / l1_pids_limit"),
                ("L1 镜像已配置", bool(v.l1_image), "--l1-image"),
                ("Lean 项目已指定", bool(v.project_dir), "--lean-project"),
                ("Lean 工具链目录已指定", bool(v.lean_bin), "--lean-bin"),
                ("Goldbach 仓库已指定", bool(v.goldbach_repo), "--goldbach-repo"),
                ("Toolkit 目录已指定", bool(v.toolkit_dir), "--toolkit-dir"),
            ])
        return rows

    def update(self, data, actor):
        if isinstance(data, dict) and data.get("key") == "advanced_worker_overrides":
            return self.update_worker_authorization(data, actor)
        if not isinstance(data, dict) or set(data) != {"key", "value", "expected"}:
            raise ValueError("需要配置项、目标值与读取时的值")
        key, value, expected = data["key"], data["value"], data["expected"]
        if not isinstance(key, str) or key not in self.owners:
            raise ValueError("无效配置项或原值")
        kind = CONTROLS[key][-1]
        expected_types = (str,) if kind is str else (float, int)
        if type(expected) not in expected_types:
            raise ValueError("无效配置项或原值")
        if value is not None:
            self.validate(key, value)
        with self.lock:
            if self.current(key) != expected:
                raise StaleSetting("配置已由其他管理员更新，请重新载入后再保存")
            effective = self.apply_override(key, value)
            logging.getLogger(__name__).info("Admin %s set %s from %s to %s",
                                             self.server.redact_public_metadata(actor), key, expected, effective)
            return {"key": key, "value": effective}

    def update_worker_authorization(self, data, actor):
        key = "advanced_worker_overrides"
        if key not in self.owners:
            raise ValueError("验证器准入未启用")
        if set(data) != {"key", "member_id", "worker_id", "expected", "value"}:
            raise ValueError("需要成员 ID、Worker ID、原授权和目标授权")
        member, worker, expected, value = (data[field] for field in ("member_id", "worker_id", "expected", "value"))
        if (not isinstance(member, str) or not MEMBER.fullmatch(member)
                or not isinstance(worker, str) or not WORKER.fullmatch(worker)
                or type(expected) is not bool or type(value) is not bool):
            raise ValueError("无效的高级 Verifier 授权")
        with self.lock:
            policy = self.service.verifier.policy()
            if (worker in policy.advanced.get(member, ())) != expected:
                raise StaleSetting("授权已由其他管理员更新，请重新载入后再保存")
            self.apply_override(key, {**self.current(key), f"{member}:{worker}": value})
            who, pair = self.server.redact_public_metadata([actor, f"{member}:{worker}"])
            logging.getLogger(__name__).info("Admin %s set advanced authorization for %s to %s", who, pair, value)
        return {"key": key, "member_id": member, "worker_id": worker, "value": value}

    def apply_override(self, key, value):
        # The caller holds the settings lock from comparison through publication.
        changes = self.overrides.copy()
        if value is None or value == self.startup[key]:
            changes.pop(key, None)
        else:
            changes[key] = value
        if self.path is not None:
            self.persist(changes)
        effective = changes.get(key, self.startup[key])
        self.apply(key, effective)
        self.overrides = changes
        return effective

    def persist(self, changes):
        # The operator chooses the private destination at startup. Publish a complete file or keep the old one.
        temp = None
        try:
            with NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.path.parent, delete=False) as stream:
                temp = Path(stream.name)
                json.dump(changes, stream, indent=2)
                stream.write("\n")
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temp, self.path)
        finally:
            if temp is not None:
                temp.unlink(missing_ok=True)
