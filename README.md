# cron-manager

macOS 사용자 crontab을 터미널에서 관리하는 Rust 기반 인터랙티브 CUI 도구입니다.

`crontab -e`를 직접 실행하지 않고 macOS cron spool 파일을 읽고 쓰며, 사용자가 cron 문법을 몰라도 일정 프리셋을 선택해 작업을 등록할 수 있게 만드는 것을 목표로 합니다.

> Note: macOS에서는 cron보다 `launchd`가 권장되는 경우가 많습니다. 이 프로젝트는 의도적으로 사용자 crontab을 관리하는 도구입니다.

## Features

- `status`: 등록된 cron 목록, 최근 실행 결과, 다음 실행 시각, 남은 시간 표시
- `add`: 선택형 마법사로 새 cron 등록
- `rm`, `del`, `remove`, `delete`: cron 제거
- cron 실행 명령을 래퍼로 감싸 성공/실패, exit code, stdout/stderr tail 저장
- job별 최근 실행 로그 100개만 SQLite에 보관
- root 권한으로 실행하더라도 실제 cron은 대상 사용자 crontab에 설치

## Requirements

- macOS
- Rust stable `1.95.0`
- 직접 spool 적용을 위한 관리자 권한

Rust toolchain은 저장소의 `rust-toolchain.toml`에 고정되어 있습니다.

## Build

```sh
cargo build --release
```

빌드 결과:

```text
target/release/cron-manager
```

개발 중에는 아래처럼 실행할 수 있습니다.

```sh
cargo run -- status
cargo run -- add
```

## Usage

macOS cron spool은 일반 사용자 권한으로 쓰기 어렵기 때문에, 실제 적용 명령은 보통 `sudo`로 실행합니다.

```sh
sudo cron-manager status
sudo cron-manager add
sudo cron-manager rm
```

`sudo`로 실행하면 대상 사용자는 기본적으로 `SUDO_USER`입니다. 즉, root crontab이 아니라 sudo를 실행한 사용자의 crontab에 적용됩니다.

다른 사용자를 명시하려면 `--user`를 사용합니다.

```sh
sudo cron-manager --user alice status
```

지원 명령:

```text
cron-manager [OPTIONS] [COMMAND]

Commands:
  status
  add
  rm

Options:
      --user <USER>  Target macOS user. Defaults to SUDO_USER when run with sudo.
  -h, --help         Print help
  -V, --version      Print version
```

`rm`은 `del`, `remove`, `delete` alias도 지원합니다.

## How It Works

cron-manager는 대상 사용자의 crontab spool 파일을 읽고 씁니다.

```text
/var/at/tabs/<user>
```

새 cron을 저장할 때 실제 command는 다음과 같은 내부 래퍼 명령으로 변환됩니다.

```text
cron-manager __run --id <job-id> --cmd-b64 <base64-command>
```

cron은 여전히 대상 사용자의 crontab으로 실행되므로, 실제 작업도 해당 사용자 권한으로 실행됩니다. 래퍼는 원래 명령을 `/bin/sh -c`로 실행한 뒤 실행 결과를 SQLite에 기록합니다.

## Data Location

대상 사용자별 상태 파일은 아래에 저장됩니다.

```text
~/Library/Application Support/cron-manager/
```

주요 파일:

- `cron-manager.sqlite`: job metadata와 실행 로그
- `backups/`: crontab 변경 전 백업
- `<user>.lock`: 동시 적용 방지 lock file

SQLite 실행 로그는 job별 최근 100개만 유지합니다. stdout/stderr는 각각 마지막 8 KiB만 저장합니다.

## Safety

이 도구는 `crontab <file>` 방식이 아니라 macOS cron spool 파일을 직접 교체합니다.

적용 시 다음 안전장치를 사용합니다.

- 변경 전 crontab 백업 생성
- 임시 파일 작성 후 원자적 rename
- `0600` 권한 적용
- 대상 사용자 owner/group 복원
- spool directory mtime 갱신으로 cron reload 유도
- 사용자별 lock file로 동시 실행 방지

그래도 직접 spool 수정은 macOS가 공식적으로 권장하는 방식은 아닙니다. 중요한 crontab이 있는 환경에서는 먼저 dry-run용 임시 디렉터리로 동작을 확인하세요.

## Dry Run

실제 `/var/at/tabs`를 건드리지 않고 테스트하려면 아래 환경 변수를 사용합니다.

```sh
export CRON_MANAGER_SPOOL_DIR="$(mktemp -d /tmp/cron-manager-spool.XXXXXX)"
export CRON_MANAGER_STATE_DIR="$(mktemp -d /tmp/cron-manager-state.XXXXXX)"

cargo run -- add
cargo run -- status
```

이 모드에서는 root 권한 없이도 임시 spool 파일에 적용 흐름을 확인할 수 있습니다.

## Development

```sh
cargo fmt
cargo check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

현재 테스트는 crontab 파싱, 래퍼 job id 추출, SQLite job별 최근 100개 pruning을 검증합니다.

## Limitations

- macOS 사용자 crontab 중심으로 설계되었습니다.
- `/etc/crontab` 시스템 crontab 형식은 관리 대상이 아닙니다.
- `@reboot`는 다음 실행 시각을 계산할 수 없어 status에서 "on reboot"로 표시합니다.
- 기존 수동 cron 항목은 앱에서 저장되는 시점부터 래퍼 형태로 변환되어 실행 상태 추적이 시작됩니다.
