#!/bin/bash
# 构建服务端镜像，装进一台单机 k3s 并等它换好；没换好就退回原来的版本。
#   SSH='ssh admin@host' HOST=muliao.example.com NAMESPACE=muliao deploy/server/deploy.sh
#   … deploy/server/deploy.sh back <镜像> <备份>    手动退回：输出里「previous:」那一行给的两个值
# SSH 是能登上那台机器的命令（要有免密 sudo，机器上要有 sqlite3）。第一次部署前先建好配置：
#   kubectl -n $NAMESPACE create secret generic muliao-config --from-file=config.toml
# 表结构会自动升级而且退不回去，所以换之前先在卷里备份一份数据库，留最近 2 份。
# 退回时表结构没变就只换回旧镜像，数据不动；变了（旧程序打不开新库）就停下服务，打印从备份恢复的做法。
# 要异地备份就再给 BACKUP_BUCKET（阿里云 OSS 的桶）、BACKUP_REGION（如 cn-shanghai）和 TIMEZONE，并先建好密钥：
#   kubectl -n $NAMESPACE create secret generic muliao-oss --from-env-file=oss.env
# 第一次之后手动验证一遍：kubectl -n $NAMESPACE create job --from=cronjob/backup-verify first
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${SSH:?}" "${HOST:?}" "${NAMESPACE:?}"
k="kubectl -n $NAMESPACE"
# 卷在容器里挂在哪（k8s.yaml），config.toml 的 data_dir 要是它
mount=/var/lib/muliao

# 换回旧镜像。$1 旧镜像，$2 换之前的备份（容器里的路径）。
# 停下服务之后哪一步不成，都换回回滚前的镜像再启动，不让服务停在那里。
# 会在 `||` 后面调，那里 set -e 不起作用，所以每步自己判断。
back() {
  local old=$1 copy=$2 cur dir now was
  local q="SELECT domain, version FROM schema_version ORDER BY domain"
  $SSH "sudo k3s ctr -n k8s.io images ls -q name==$old | grep -q ." || {
    echo "$old is not on the server any more, not rolling back" >&2
    return 1
  }
  cur=$($SSH "$k get deploy muliao -o jsonpath='{.spec.template.spec.containers[0].image}'") || return 1
  restart() {
    echo "$1; starting $cur again" >&2
    $SSH "$k set image deploy/muliao muliao=$cur && $k scale deploy/muliao --replicas=1"
    return 1
  }
  echo "rolling back to $old" >&2
  # 先等正在跑的进程完全停下：它可能正在升级表结构，停下之前看到的不算数
  $SSH "$k scale deploy/muliao --replicas=0" || return 1
  $SSH "for i in \$(seq 100); do [ -z \"\$($k get pod -l app=muliao -o name)\" ] && exit 0; sleep 3; done; exit 1" ||
    { restart "the pod did not stop"; return 1; }
  dir=$($SSH "kubectl get pv \$($k get pvc data -o jsonpath='{.spec.volumeName}') -o jsonpath='{.spec.hostPath.path}{.spec.local.path}'") &&
    now=$($SSH "sudo sqlite3 -readonly $dir/muliao.db '$q'") &&
    was=$($SSH "sudo sqlite3 -readonly $dir/${copy#"$mount"/} '$q'") ||
    { restart "could not compare the schema with the copy"; return 1; }
  if [ -z "$was" ] || [ "$now" != "$was" ]; then
    cat >&2 <<EOF
the schema was upgraded, so $old cannot open the database.
To go back, restore the copy made before the upgrade (what was written since then is lost):
  $k scale deploy/muliao --replicas=0
  on the server, in $dir: move muliao.db, muliao.db-wal, muliao.db-shm aside,
  copy ${copy#"$mount"/} to muliao.db, chown 65532:65532 muliao.db, then
  $k set image deploy/muliao muliao=$old && $k scale deploy/muliao --replicas=1
With off-site backups on, first: $k scale deploy/litestream --replicas=0, and afterwards see docs/rewrite.md「备份」.
EOF
    restart "not rolled back"
    return 1
  fi
  $SSH "$k set image deploy/muliao muliao=$old && $k scale deploy/muliao --replicas=1" &&
    $SSH "$k rollout status deploy/muliao --timeout=300s" ||
    { restart "$old did not come up"; return 1; }
  echo "rolled back to $old; the data was not touched" >&2
}

if [ "${1:-}" = back ]; then
  back "${2:?}" "${3:?}"
  exit
fi

if [ -n "${BACKUP_BUCKET:-}" ]; then
  : "${BACKUP_REGION:?}" "${TIMEZONE:?}"
elif $SSH "$k get cronjob backup-verify >/dev/null 2>&1"; then
  echo "off-site backups are on: give BACKUP_BUCKET, BACKUP_REGION and TIMEZONE, or they stay on the old version" >&2
  exit 1
fi
# 没有就是空的；连不上则出错退出，不当成第一次部署
old=$($SSH "$k get deploy muliao --ignore-not-found -o jsonpath='{.spec.template.spec.containers[0].image}'")
if [ -n "$old" ]; then
  was=${old##*:}
  was=${was%%-*}
  # 别盖掉别人刚部署、这里还没有的提交；有意装旧版本就给 ANY_COMMIT=1
  if [ -z "${ANY_COMMIT:-}" ] && ! git merge-base --is-ancestor "$was" HEAD 2>/dev/null; then
    echo "the running $old is not in this branch (git fetch, then merge or rebase)" >&2
    exit 1
  fi
fi
# 协议版本变了，换完服务端客户端就连不上了，得由客户端那边两边一起升：deploy/client/macos.sh install --with-server
if [ -n "$old" ] && [ -z "${WITH_CLIENT:-}" ]; then
  protocol() { git show "$1:crates/protocol/src/lib.rs" | grep -E '^pub const VERSION'; }
  if ! running=$(protocol "$was" 2>/dev/null); then
    echo "the running $old is not a commit here (git fetch?), cannot tell whether the protocol changed" >&2
    exit 1
  fi
  if [ "$running" != "$(protocol HEAD)" ]; then
    echo "the protocol version changed; upgrade both with deploy/client/macos.sh install --with-server" >&2
    exit 1
  fi
fi
tag=$(git rev-parse --short HEAD)$([ -z "$(git status --porcelain)" ] || date +-%m%d%H%M%S)
image=muliao-server:$tag
docker buildx build -q -f deploy/server/Dockerfile --platform linux/amd64 -t "$image" --load .
docker save "$image" | gzip -1 | $SSH 'gunzip | sudo k3s ctr -n k8s.io images import -' | tail -1
$SSH "kubectl get ns $NAMESPACE >/dev/null 2>&1 || kubectl create ns $NAMESPACE"
if [ -n "$old" ]; then
  copy=$($SSH "$k exec deploy/muliao -- muliao-server backup /etc/muliao/config.toml")
  echo "previous: $old $copy"
fi
sed -e "s|IMAGE|docker.io/library/$image|" -e "s|HOST|$HOST|" deploy/server/k8s.yaml | $SSH "$k apply -f -"
if ! $SSH "$k rollout status deploy/muliao --timeout=900s"; then
  echo "$image did not come up" >&2
  [ -z "$old" ] || back "$old" "$copy" || true
  exit 1
fi
if [ -n "${BACKUP_BUCKET:-}" ]; then
  # 那台机器不一定拉得到 Docker Hub，缺的从这里送过去
  for other in $(grep -oE 'docker.io/[^ ]+' deploy/server/backup.yaml | sort -u); do
    $SSH "sudo k3s ctr -n k8s.io images ls -q name==$other | grep -q ." && continue
    docker pull -q --platform linux/amd64 "$other"
    docker save --platform linux/amd64 "$other" | gzip -1 | $SSH 'gunzip | sudo k3s ctr -n k8s.io images import -' | tail -1
  done
  sum=$( (echo "$BACKUP_BUCKET $BACKUP_REGION"; sed '/^---$/q' deploy/server/backup.yaml) | shasum | cut -c1-12)
  sed -e "s|@IMAGE@|docker.io/library/$image|" -e "s|@BUCKET@|$BACKUP_BUCKET|" -e "s|@REGION@|$BACKUP_REGION|" \
    -e "s|@TIMEZONE@|$TIMEZONE|" -e "s|@SUM@|$sum|" \
    deploy/server/backup.yaml | $SSH "$k apply -f -"
  $SSH "$k rollout status deploy/litestream --timeout=120s"
  # 从这时起，很久没有验证成功就会通知用户
  $SSH "$k exec deploy/muliao -- muliao-server backup mark /etc/muliao/config.toml"
fi
# 只留现在的和换下来的那个，好退回去（ctr 按名字排，不按时间，所以点名留）；
# 同一个版本再部署一次时换下来的就是它自己，不知道上一个是哪个，不删
[ "$old" = "docker.io/library/$image" ] || $SSH "sudo k3s ctr -n k8s.io images ls -q name~=library/muliao-server | grep -vxF -e docker.io/library/$image -e '${old:-none}' | xargs -r sudo k3s ctr -n k8s.io images rm" >/dev/null || true
echo "deployed $image to https://$HOST"
