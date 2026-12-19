# KasKelasKu

## Update terbaru: Rust (jauh lebih ringan)

Versi baru KasKelasKu ditulis ulang dengan **Rust** dan jauh lebih ringan:
satu binary server lokal + UI web statis, tanpa framework UI native dan tanpa
runtime berat. Fitur tetap sama: kas kelas offline, peran Bendahara/Ketua/Guru
Wali/Siswa, status lunas per murid, laporan PDF/CSV, backup/restore JSON,
penguncian bulan oleh Ketua, verifikasi Guru Wali, dan tema terang/gelap.

SQLite tetap polos, skema dan trigger diambil dari `lib/data/schema.sql`.

```sh
cargo test
cargo clippy --all-targets -- -D warnings
python3 tool/check_schema.py
cargo run --release
```

Buka `http://127.0.0.1:8080`. Data disimpan di `KASKELASKU_DATA_DIR`, atau
`$XDG_DATA_HOME/kaskelasku`, atau `~/.local/share/kaskelasku`. Port diatur lewat
`KASKELASKU_PORT` (default 8080). Server hanya mendengarkan `127.0.0.1`.

## Versi Flutter (lama)

Aplikasi kas kelas offline Android/iOS. Tanpa akun, tanpa sandi, tanpa enkripsi:
buka aplikasi langsung masuk sebagai Bendahara.

APK produksi terbaru: `dist/KasKelasKu-1.2.4-arm64.apk` (19 MB), arm32: `dist/KasKelasKu-1.2.4-armeabi-v7a.apk` (17 MB).
Petunjuk pemasangan, checksum dan signing: [`docs/ANDROID-RELEASE.md`](docs/ANDROID-RELEASE.md).

## Menjalankan

Flutter **3.24.0 menyertakan Dart 3.5.0**, bukan Dart 3.4. Batas bahasa proyek tetap >=3.4.

```sh
flutter pub get
flutter analyze
flutter test --coverage
python3 tool/check_schema.py
python3 tool/check_coverage.py
flutter run -d <ID-perangkat-dari-flutter-devices>
```

Android memerlukan SDK dan Java 17. iOS memerlukan macOS, Xcode dan CocoaPods.
Android minimum API 23. Konfigurasi signing rilis wajib disediakan sendiri;
build rilis tidak memakai kunci debug.

## Alur

1. Buka aplikasi, isi nama. Pengguna pertama otomatis menjadi Bendahara.
2. Tambah anggota dengan nama dan peran. Tidak ada sandi dan tidak ada ID akun.
   Untuk daftar murid satu kelas, pakai "Tambah banyak murid sekaligus"
   (satu nama per baris).
3. Tab Anggota menampilkan status bayar bulan ini per murid: Lunas beserta
   nominalnya atau Belum bayar, plus ringkasan "x dari y murid sudah bayar".
   Tombol Bayar pada baris murid langsung membuka entry dengan nama dan
   kategori Kas terisi.
4. Ganti pengguna lewat chip nama di bilah atas atau kartu Pengguna di Setelan.
5. Bendahara mencatat/menghapus transaksi, mengatur target kas bulanan, dan mengelola anggota.
6. Ketua menyetujui dan mengunci bulan. Guru Wali memverifikasi setelah penguncian.
7. Semua peran membaca saldo, riwayat, dan laporan. Backend tetap memeriksa peran tiap mutasi.

Entry transaksi: nominal dengan chip tambah cepat, chip penyetor, chip kategori,
dan pemilih tanggal. Keterangan kosong otomatis memakai kategori.
Duplikat fingerprint meminta konfirmasi sebelum disimpan.

Target kas adalah target total kelas per bulan, bukan target per siswa.
Iuran per murid diatur terpisah di sheet Atur target: status Lunas baru muncul
kalau total setoran murid bulan itu mencapai iuran tersebut, dan setoran
sebagian ditandai "Kurang Rp …".
Riwayat dipaginasi 100 baris dengan pencarian dan filter bulan.

## Data

- Database SQLite polos di direktori support aplikasi (`kaskelasku.db`).
- Backup berupa JSON polos `.json` berisi anggota, transaksi, laporan dan audit.
- Pemulihan hanya ke data kosong; tidak ada merge atau penimpaan ledger lama.
- Laporan dibagikan sebagai PDF/CSV biasa lewat lembar berbagi sistem.
- Database lama berformat SQLCipher tidak bisa dibuka; saat pertama dibuka berkas
  itu dipindahkan ke `kaskelasku.db.legacy` dan aplikasi mulai dengan data kosong.

**Data tidak dienkripsi.** Siapa pun yang membuka aplikasi atau menyalin berkas
database dapat melihat dan mengubah isi. Backup JSON juga terbaca bebas.
Simpan dan bagikan hanya lewat kanal tepercaya.

## Struktur

- `lib/models.dart`: model, validasi, fingerprint SHA-256.
- `lib/data/schema.sql`: constraint, indeks, audit, trigger bulan terkunci.
- `lib/data/repository.dart`: SQLite, sesi pengguna, izin per peran, backup/restore.
- `lib/data/backup.dart`: validasi cadangan sebelum menyentuh database aktif.
- `lib/data/exports.dart`: PDF multi-halaman, CSV aman formula, backup JSON atomik.
- `lib/view_model.dart`: MVVM, Riverpod 1.
- `lib/main.dart`: layar, tema terang/gelap, sheet entry transaksi.
- `integration_test/reports_test.dart`: database asli, ekspor, penguncian, 10.000 baris.

## QA

- `flutter analyze --fatal-infos` bersih.
- `flutter test --coverage` lulus; gate coverage 100% wajib.
- `python3 tool/check_schema.py` menguji invariansi SQLite asli.
- Tes integrasi memerlukan emulator/perangkat Android; bukan bukti performa perangkat.

Belum dicakup: audit aksesibilitas TalkBack/VoiceOver, uji kedua platform di
perangkat nyata, dan pengujian disk penuh/corruption/crash injection.
