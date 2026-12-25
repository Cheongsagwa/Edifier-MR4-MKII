# MR4 MKII

Edifier MR4 MKII 스피커를 PC에서 조절하는 Windows 트레이 앱. 볼륨, 음소거, 사운드 모드(모니터 / 음악 / 사용자 지정), 9밴드 EQ를 블루투스로 바꾼다. Rust와 Slint로 만들었다.

![기본 화면과 EQ 화면](docs/screenshot.png)

## 설치
1. [릴리스](https://github.com/Cheongsagwa/Edifier-MR4-MKII/releases/latest)에서 zip을 받아 원하는 폴더에 푼다.
2. `MR4 MK2.exe`를 실행한다. 따로 설치할 것은 없다.

Windows 11 64비트에서 확인했다. 서명이 없는 앱이라 처음 켤 때 Windows가 경고할 수 있다.

## 쓰는 법
- 페어링은 필요 없고 PC의 블루투스만 켜져 있으면 된다.
- 트레이의 스피커를 누르면 볼륨 창이 열린다. 다시 누르거나 다른 곳을 누르면 닫힌다.
- 스피커는 한 번에 한 기기만 받는다. 휴대폰의 ConneX 앱을 쓰려면 설정에서 스피커 연결을 끈다.
- 펌웨어는 버전만 보인다. 업데이트는 실패하면 스피커가 고장 날 수 있어 ConneX 앱에서 한다.

## 빌드
```powershell
./release.ps1
```

결과는 `dist` 폴더에 나온다. `cargo test`로 확인하고, `cargo test -- --ignored --nocapture`는 실제 스피커 값을 바꿨다가 되돌린다.

## 참고
화면은 [Slint](https://slint.dev)로 만들었다. 통신 규격은 [edifier-mr-volume](https://github.com/tomcoolpxl/edifier-mr-volume)과 [mr5-control](https://github.com/lkgiovani/mr5-control)(둘 다 MIT)을 참고하고 실제 스피커로 확인했다. 글꼴은 [Pretendard](https://github.com/orioncactus/pretendard)(OFL)다. Edifier와 관계없는 개인 프로젝트다.
