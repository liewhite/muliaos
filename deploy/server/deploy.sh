#!/bin/bash
# 构建服务端镜像，装进一台单机 k3s 并等它换好；没换好就退回原来的版本。
#   SSH='ssh admin@host' HOST=muliao.example.com NAMESPACE=muliao deploy/server/deploy.sh
#   … deploy/server/deploy.sh back <镜像> <备份> [restore]    手动退回：输出里「previous:」那一行给的两个值；
#     表结构变了的话要加 restore 才放回备份（新版本跑过一阵再退，丢的是这一阵写下的全部）
# SSH 是能登上那台机器的命令（要有免密 sudo，机器上要有 sqlite3）。第一次部署前先建好配置：
#   kubectl -n $NAMESPACE create secret generic muliao-config --from-file=config.toml
# 表结构会自动升级而且退不回去，所以换之前先在卷里备份一份数据库，留最近 2 份。
# 退回时表结构没变就只换回旧镜像，数据不动；变了（旧程序打不开新库）就放回这份备份再换，现在的库挪进卷里的 failed-<时间>/。
# 要异地备份就再给 BACKUP_BUCKET（阿里云 OSS 的桶）、BACKUP_REGION（如 cn-shanghai）和 TIMEZONE，并先建好密钥：
#   kubectl -n $NAMESPACE create secret generic muliao-oss --from-env-file=oss.env
# 第一次之后手动验证一遍：kubectl -n $NAMESPACE create job --from=cronjob/backup-verify first
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${SSH:?}" "${HOST:?}" "${NAMESPACE:?}"
k="kubectl -n $NAMESPACE"
# 卷在容器里挂在哪（k8s.yaml），config.toml 的 data_dir 要是它
mount=/var/lib/muliao

# 换回旧镜像。$1 旧镜像，$2 换之前的备份（容器里的路径），$3 是 restore 才许放回备份。
# 表结构没变就只换镜像；变了（旧程序打不开新库）就先放回换版前的备份：现在的库挪进卷里的
# failed-<时间>/ 留着，备份之后写下的丢掉。开着异地备份的话，Litestream 先停，放回后从这份接着备份。
# 停下服务之后哪一步不成，都回到回滚前（挪走的库放回去，启动原来的镜像），不让服务停在那里。
# 会在 `||` 后面调，那里 set -e 不起作用，所以每步自己判断。
back() {
  local old=$1 copy=${2#"$mount"/} restore=${3:-} cur dir now was lite failed=
  local q="SELECT domain, version FROM schema_version ORDER BY domain"
  # 挪的时候 muliao.db 最后挪：它在 failed 目录里，就说明都挪完了
  local files=".muliao.db-litestream muliao.db-wal muliao.db-shm muliao.db"
  $SSH "sudo k3s ctr -n k8s.io images ls -q name==$old | grep -q ." || {
    echo "$old is not on the server any more, not rolling back" >&2
    return 1
  }
  # 没有 litestream 就是空的，被人停掉的是 0
  cur=$($SSH "$k get deploy muliao -o jsonpath='{.spec.template.spec.containers[0].image}'") &&
    lite=$($SSH "$k get deploy litestream --ignore-not-found -o jsonpath='{.spec.replicas}'") || return 1
  gone() { $SSH "for i in \$(seq 100); do [ -z \"\$($k get pod -l app=$1 -o name)\" ] && exit 0; sleep 3; done; exit 1"; }
  # 停掉过就开回去；放回了备份的话，它见远端比本地新，从这份库重新打底
  lite_up() { [ -z "$lite" ] || [ "$lite" = 0 ] || $SSH "$k scale deploy/litestream --replicas=$lite"; }
  restart() {
    echo "$1; starting $cur again" >&2
    if [ -n "$failed" ]; then
      # 挪完了的话，放回的备份可能已被旧镜像打开过，挪进 failed 目录；挪走的都搬回原位
      $SSH "$k scale deploy/muliao --replicas=0" && gone muliao &&
        $SSH "cd $dir && sudo sh -ec 'rm -f muliao.db.restoring
          if [ -e $failed/muliao.db ]; then
            rm -f continue-backup muliao.db-wal muliao.db-shm
            [ ! -e muliao.db ] || mv muliao.db $failed/restored.db
            [ ! -e $failed/.muliao.db-litestream ] || rm -rf .muliao.db-litestream
          fi
          for f in $files; do [ ! -e $failed/\$f ] || mv $failed/\$f .; done
          [ -e muliao.db ]'" || {
        echo "could not put the database back, it is in $dir/$failed: the server stays stopped" >&2
        return 1
      }
    fi
    $SSH "$k set image deploy/muliao muliao=$cur && $k scale deploy/muliao --replicas=1"
    lite_up
    return 1
  }
  echo "rolling back to $old" >&2
  # 先等正在跑的进程完全停下：它可能正在升级表结构，停下之前看到的不算数
  $SSH "$k scale deploy/muliao --replicas=0" || return 1
  gone muliao || { restart "the pod did not stop"; return 1; }
  dir=$($SSH "kubectl get pv \$($k get pvc data -o jsonpath='{.spec.volumeName}') -o jsonpath='{.spec.hostPath.path}{.spec.local.path}'") &&
    now=$($SSH "sudo sqlite3 -readonly $dir/muliao.db '$q'") &&
    was=$($SSH "sudo sqlite3 -readonly $dir/$copy '$q'") && [ -n "$was" ] ||
    { restart "could not compare the schema with the copy"; return 1; }
  if [ "$now" != "$was" ]; then
    [ "$restore" = restore ] || { restart "the schema was upgraded: $old needs the copy put back, which loses what was written since (add restore)"; return 1; }
    echo "the schema was upgraded, so $old cannot open the database: putting back $copy" >&2
    # Litestream 一直开着库，换文件前要停干净
    if [ -n "$lite" ] && [ "$lite" != 0 ]; then
      $SSH "$k scale deploy/litestream --replicas=0" && gone litestream ||
        { restart "litestream did not stop"; return 1; }
    fi
    # 先拷好备份再挪走现在的库。.muliao.db-litestream 记的是现在这份的同步进度，一起挪走；
    # 没有它 Litestream 见远端已有备份会拒绝启动，所以放一个 continue-backup 放行（用一次就删）
    failed=failed-$(date +%Y%m%d-%H%M%S)
    $SSH "cd $dir && sudo sh -ec 'cp $copy muliao.db.restoring; chown 65532:65532 muliao.db.restoring; mkdir $failed
      for f in $files; do [ ! -e \$f ] || mv \$f $failed/; done
      mv muliao.db.restoring muliao.db
      [ -z \"$lite\" ] || { touch continue-backup; chown 65532:65532 continue-backup; }'" ||
      { restart "could not put back $copy"; return 1; }
  fi
  $SSH "$k set image deploy/muliao muliao=$old && $k scale deploy/muliao --replicas=1" &&
    $SSH "$k rollout status deploy/muliao --timeout=300s" ||
    { restart "$old did not come up"; return 1; }
  lite_up
  if [ -n "$failed" ]; then
    echo "rolled back to $old with the database from $copy; the one it replaced is in $dir/$failed" >&2
  else
    echo "rolled back to $old; the data was not touched" >&2
  fi
}

if [ "${1:-}" = back ]; then
  back "${2:?}" "${3:?}" "${4:-}"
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
# 镜像名带上 namespace：同一台机器上的几套（比如演练用的）各清各的旧镜像
image=muliao-server-$NAMESPACE:$tag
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
  # 新版本一直没起来，备份之后写下的很少，放回备份也没什么可丢
  [ -z "$old" ] || back "$old" "$copy" restore || true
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
[ "$old" = "docker.io/library/$image" ] || $SSH "sudo k3s ctr -n k8s.io images ls -q 'name~=^docker.io/library/muliao-server-$NAMESPACE:' | grep -vxF -e docker.io/library/$image -e '${old:-none}' | xargs -r sudo k3s ctr -n k8s.io images rm" >/dev/null || true
echo "deployed $image to https://$HOST"
