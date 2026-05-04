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

## Installation

일반 사용자는 Homebrew tap으로 설치하는 것을 권장합니다.

```sh
brew tap jeyraof/tap
brew install cron-manager
sudo cron-manager status
```

Homebrew는 GitHub Release에 올라간 `aarch64-apple-darwin` tarball을 내려받아 `cron-manager` 바이너리를 설치합니다. M1/M2/M3/M4 Mac은 모두 같은 Apple Silicon 바이너리를 사용합니다.

수동 설치가 필요하면 Release의 `cron-manager-vX.Y.Z-aarch64-apple-darwin.tar.gz` 파일을 내려받아 설치합니다.

```sh
tar -xzf cron-manager-v0.1.0-aarch64-apple-darwin.tar.gz
cd cron-manager-v0.1.0-aarch64-apple-darwin
sudo install -m 755 cron-manager /usr/local/bin/cron-manager
sudo /usr/local/bin/cron-manager status
```

수동 다운로드한 미서명 바이너리가 macOS quarantine에 막히면 아래 명령으로 해제합니다.

```sh
xattr -d com.apple.quarantine /usr/local/bin/cron-manager
```

cron-manager는 cron에 자기 실행 파일 경로를 저장합니다. 먼저 최종 경로에 설치한 뒤 `add`를 실행하고, 설치 후 바이너리를 다른 위치로 옮기지 마세요.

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

Apple Silicon Mac용 릴리스 바이너리를 로컬에서 만들려면 아래처럼 빌드합니다.

```sh
MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --target aarch64-apple-darwin
```

M1/M4는 같은 `aarch64-apple-darwin` 타깃을 사용합니다.

## Release

정식 릴리스는 GitHub tag 기반으로 생성합니다.

1. `Cargo.toml`의 `version`을 릴리스 버전으로 맞춥니다.
2. 변경 사항을 `main`에 push합니다.
3. 같은 버전의 tag를 만들고 push합니다.

```sh
git tag v0.1.0
git push origin v0.1.0
```

tag가 `v*.*.*` 형식이면 GitHub Actions가 다음 작업을 수행합니다.

- macOS arm64 runner에서 Rust `1.95.0` 설치
- `cargo fmt --check`
- `cargo test --locked`
- `cargo clippy --locked --all-targets --all-features -- -D warnings`
- `aarch64-apple-darwin` release build
- `cron-manager-v0.1.0-aarch64-apple-darwin.tar.gz` 패키징
- SHA256 checksum 생성
- GitHub Release asset 업로드
- `jeyraof/homebrew-tap` Formula 자동 갱신

tag 버전과 `Cargo.toml`의 package version이 다르면 릴리스는 실패합니다.

릴리스 workflow가 Homebrew tap을 갱신하려면 한 번만 아래 준비가 필요합니다.

```sh
gh repo create jeyraof/homebrew-tap --public --clone=false
```

그리고 `cron-manager` 저장소의 GitHub Actions secret에 `HOMEBREW_TAP_TOKEN`을 추가합니다. fine-grained token을 쓰는 경우 repository access는 `jeyraof/homebrew-tap`만 선택하고, repository permissions에서 `Contents: Read and write`를 부여합니다.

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
