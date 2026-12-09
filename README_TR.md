# A2Tools DPS Meter

[![License](https://img.shields.io/badge/License-GPL--3.0-blue.svg)](LICENSE)
[![GitHub Issues](https://img.shields.io/github/issues/taengu/A2Tools-DPS-Meter)](https://github.com/taengu/A2Tools-DPS-Meter/issues)
[![GitHub Pull Requests](https://img.shields.io/github/issues-pr/taengu/A2Tools-DPS-Meter)](https://github.com/taengu/A2Tools-DPS-Meter/pulls)

AION 2 için gerçek zamanlı oyun üstü DPS sayacı. Oyunun ağ paketlerini yakalayarak hasarı, yetenekleri ve savaş istatistiklerini gösterir.

**[AION 2 DPS sayacının web sitesi a2tools.app](https://a2tools.app)** üzerinden sayacı indirebilir, paylaşılan savaş kayıtlarına, sıralama tablolarına ve sınıf istatistiklerine ulaşabilirsiniz.

**[En son sürümü indir](https://github.com/taengu/A2Tools-DPS-Meter/releases)** | **[A2Tools.app](https://a2tools.app)** | [Kod imzalama politikası](#kod-imzalama-politikası)

[English](README.md) | [한국어](README_KO.md) | [简体中文](README_ZH.md) | [繁體中文](README_ZH-TW.md)

## Özellikler

- Gerçek zamanlı DPS takibi ve oyuncu bazında ayrıntılı istatistikler
- Yetenek bazında hasar analizi ve kritik vuruş, arkadan saldırı, savuşturma, çift vuruş ve kusursuz vuruş oranları. Blok, kusursuz blok, dayanıklılık, yenilenme, ıska ve direnç sütunları isteğe bağlıdır.
- DoT (zamanla verilen hasar) takibi
- Çağrılan varlıkların hasarı, onları çağıran oyuncunun hasarına eklenir
- Birden çok hedef seçimi modu (Yalnızca boss’lar, Son vurduğunuz düşman, Tüm düşmanlar bir arada, Antrenman kuklaları)
- DPS grafiği ve zaman çizelgesi
- Savaş geçmişi ve boss savaşlarının otomatik kaydı
- Ping takibi
- On bir dil (İngilizce, Korece, Geleneksel Çince, Basitleştirilmiş Çince, Japonca, Almanca, Fransızca, İspanyolca, Portekizce, Rusça ve Türkçe)
- Her zaman üstte kalan saydam oyun üstü arayüz
- Temalar ve özelleştirme
- Sayaç sabitleme konumu (Üst, Orta, Alt)
- Başka bir bilgisayardaki OBS için yayın katmanı. Sayacı Tarayıcı Kaynağı olarak ekleyebilir ve yayında görünecek adınızı seçebilirsiniz.
- Savaş kayıtlarını [a2tools.app](https://a2tools.app/logs) sitesine yükleme, paylaşım bağlantıları, sıralama tabloları ve sınıf istatistikleri
- Windows ve Linux desteği ([Linux kılavuzu](docs/linux.md))

## Gereksinimler

**Windows**

- **Windows 10/11** (x86_64)
- Paket yakalamak için **[Npcap](https://npcap.com)** gerekir
  - Npcap kurulumu sırasında **"Install Npcap in WinPcap API-compatible Mode"** seçeneğini işaretleyin
- Ham paketleri yakalamak için **yönetici yetkileri** gerekir

**Linux** (Proton ile oynarken)

- **WebKitGTK 4.1 bulunan 64 bit (x86_64) sistemler:** Ubuntu 22.04 veya üzeri, Debian 12, Fedora 39 veya üzeri, openSUSE, Arch’ın güncel sürümü, CachyOS, Manjaro, EndeavourOS, Bazzite ve diğer imaj tabanlı Fedora dağıtımları veya Steam Deck (SteamOS, distrobox üzerinden)
- Her dağıtımın paketleri ve kurulum adımları için **[Linux kılavuzuna](docs/linux.md)** bakın

## Kurulum

1. [Npcap](https://npcap.com) kurulumunda WinPcap API uyumluluk modunu etkinleştirin
2. [Sürümler](https://github.com/taengu/A2Tools-DPS-Meter/releases) sayfasından en yeni MSI kurulum dosyasını indirin
3. Kurulum dosyasını çalıştırın
4. A2Tools DPS Meter’ı yönetici olarak çalıştırın

**Linux:** Ubuntu/Debian (.deb), Fedora/openSUSE (.rpm), Bazzite, Arch/CachyOS/Manjaro ve Steam Deck paketleri için **[Linux kılavuzuna](docs/linux.md)** bakın.

[![Ubuntu](https://img.shields.io/badge/Ubuntu-E95420?logo=ubuntu&logoColor=white)](docs/linux.md#ubuntu-debian-linux-mint-pop_os) [![Debian](https://img.shields.io/badge/Debian-A81D33?logo=debian&logoColor=white)](docs/linux.md#ubuntu-debian-linux-mint-pop_os) [![Linux Mint](https://img.shields.io/badge/Linux_Mint-87CF3E?logo=linuxmint&logoColor=white)](docs/linux.md#ubuntu-debian-linux-mint-pop_os) [![Pop!_OS](https://img.shields.io/badge/Pop%21__OS-48B9C7?logo=popos&logoColor=white)](docs/linux.md#ubuntu-debian-linux-mint-pop_os) [![Fedora](https://img.shields.io/badge/Fedora-51A2DA?logo=fedora&logoColor=white)](docs/linux.md#fedora) [![Bazzite](https://img.shields.io/badge/Bazzite-8A3FFC?logo=fedora&logoColor=white)](docs/linux.md#bazzite-silverblue-kinoite-aurora-bluefin) [![Steam Deck](https://img.shields.io/badge/Steam_Deck-1A9FFF?logo=steamdeck&logoColor=white)](docs/linux.md#steam-deck-and-steam-machine-steamos) [![openSUSE](https://img.shields.io/badge/openSUSE-73BA25?logo=opensuse&logoColor=white)](docs/linux.md#opensuse) [![Arch](https://img.shields.io/badge/Arch-1793D1?logo=archlinux&logoColor=white)](docs/linux.md#cachyos-arch-manjaro-endeavouros) [![CachyOS](https://img.shields.io/badge/CachyOS-08A88A?logo=cachyos&logoColor=white)](docs/linux.md#cachyos-arch-manjaro-endeavouros) [![Manjaro](https://img.shields.io/badge/Manjaro-35BF5C?logo=manjaro&logoColor=white)](docs/linux.md#cachyos-arch-manjaro-endeavouros) [![EndeavourOS](https://img.shields.io/badge/EndeavourOS-7F3FBF?logo=endeavouros&logoColor=white)](docs/linux.md#cachyos-arch-manjaro-endeavouros)

## Başka bir bilgisayardan yayın (OBS)

OBS ikinci bir bilgisayarda çalışıyorsa oyunun çalıştığı bilgisayardaki sayaç penceresini yakalayamaz. Sayaç, görünümünü ev ağınız üzerinden yayınlayabilir.

1. Oyunun çalıştığı bilgisayarda **Ayarlar → Yayın** bölümünü açın ve **Yayın katmanı (başka bilgisayardaki OBS)** seçeneğini etkinleştirin. Varsayılan port 18731’dir. Bu port kullanımdaysa değiştirebilirsiniz.
2. Windows Defender Güvenlik Duvarı ilk seferde sayaca izin verip vermeyeceğinizi sorar. **Özel ağlarda** (ev ağınızda) izin verin. Sayaç kendi başına güvenlik duvarı kuralı eklemez.
3. Gösterilen URL’yi kopyalayın (`http://<game PC's LAN IP>:18731/overlay?key=<key>`). Bilgisayarın birden fazla ağ adresi varsa hepsi listelenir. Yayın bilgisayarıyla aynı ağdaki adresi kullanın.
4. Yayın bilgisayarındaki OBS’ye bu URL ile bir **Tarayıcı Kaynağı** ekleyin. Arka plan saydamdır ve satırlar kaynağın genişliğine göre ölçeklenir.

Yayın katmanı boss’u, savaş süresini ve sayaçtaki satırları (ad, sınıf, DPS, hasar ve hasar payı) gösterir. Görünüm saniyede birkaç kez güncellenir. Katman salt okunurdur ve yalnızca anahtarla erişilebilir. **Yeni anahtar**, daha önce paylaşılan tüm bağlantıları geçersiz kılar. Katmandaki birkaç etiketin dilini değiştirmek için URL’ye `&lang=ko` ekleyin (`en`, `de`, `ja` gibi dil kodları da kullanılabilir). Kaynağa ayırdığınız yüksekliğe sığması için `&rows=5` ekleyerek en fazla beş satır gösterebilirsiniz. Beş satır için yükseklik, kaynağın genişliğinin yaklaşık 0,43 katıdır. Her ek satır buna genişliğin 0,07 katını ekler. Gösterilen satırların dışında kalsanız bile son satırda görünürsünüz. **Yayında görünen adınız**, yayın katmanında hangi adla görüneceğinizi belirler. Boş bırakırsanız karakter adınız gösterilir. Ayarı kapattığınızda sayaç ağ üzerinden gelen bağlantıları kabul etmeyi durdurur.

## Kaynak koddan derleme

### Ön koşullar

- [Rust](https://rustup.rs/) (en güncel kararlı sürüm)
- [Node.js](https://nodejs.org/) (v18+)
- [Npcap](https://npcap.com) kurulu olmalıdır

### Derleme

```bash
npm install
npm run tauri build
```

MSI kurulum dosyasını `src-tauri/target/release/bundle/msi/` dizininde bulabilirsiniz.

### Geliştirme

```bash
npm run tauri dev
```

### Kendinize özel bir kopya derleme (çevrimdışı)

Sayacın yalnızca oyunla iletişim kurmasını istiyorsanız çevrimiçi özellikleri içermeyen kendi kopyanızı derleyebilirsiniz.

```bash
npm install
npm run build:offline
```

Bu komut, Cargo’nun `online` özelliğini hariç tutan `tauri build -- --no-default-features --features desktop` komutunu çalıştırır. Aşağıda listelenen özelliklerin kodu derlemeye dahil edilmez. Ağ istemcisi (`reqwest`) ve Discord istemcisi derleme sırasında programa bağlanmaz. Bunu `cargo tree --no-default-features --features desktop` komutuyla doğrulayabilirsiniz.

Derleme dışında kalan özellikler

- A2 Tools hesabı, savaş kayıtlarını a2tools.app’e yükleme ve otomatik yüklemeler
- Destekçi listesini indirme (altın renkli adlar). Yerel `patrons-local.bin` dosyası çalışmaya devam eder.
- Güncelleme denetimleri ve güncelleme aracı
- Kayıtları Geliştiriciye Gönder
- Discord etkinliği (“ne oynuyorum”)
- OBS için yayın katmanı (sayacın görünümünü ağda yayınlar)
- Npcap kurulum dosyasını indirme. Önce [Npcap](https://npcap.com/#download) kurulumunu kendiniz yapın.

Ayarlar ve Geçmiş, bu derlemede bulunmayan özellikleri gizler. Paket yakalama, sayaç, Ayrıntılar, Geçmiş, Buff’lar, ekran görüntüleri ve yükleme önizlemesi çevrimdışı olarak aynı şekilde çalışır. Yükleme önizlemesi, yüklemeye dahil edilecek verileri yalnızca diske yazar.

Çevrimdışı sürümün dış bağlantıları iki durumla sınırlıdır. Yetenek ve Buff simgeleri oyunun kendi CDN’inden (`assets.playnccdn.com`) yüklenir. Pencerenin içerik güvenliği politikası başka bir kaynağa izin vermez. Sizin tıkladığınız bağlantılar (Discord, Destek) tarayıcınızda açılır. `npm install` ve Rust derlemesi, paketlerini her zamanki gibi indirir. Derlemeden çalıştırmak için `npm run dev:offline` komutunu kullanın.

## Sık sorulan sorular

**S: Sayaçta “Bağlanıyor...” yazıyor**
Y: AION 2’nin çalıştığından ve uygulamanın yönetici yetkileriyle açıldığından emin olun. VPN veya ping düşürme aracı kullanıyorsanız uygulama geri döngü (loopback) ağ bağdaştırıcısını otomatik algılar.

**S: Adım sayaçta görünmüyor**
Y: Ayarlar’a karakter adınızı ve aktör kimliğinizi (actor ID) girin. Uygulama, karakter adını AION 2 pencere başlığından otomatik algılar.

**S: Npcap kurulu ama paket yakalanmıyor**
Y: Npcap’i yeniden kurun ve kurulum sırasında “WinPcap API-compatible Mode” seçeneğinin işaretli olduğundan emin olun.

## Topluluk

- [Discord](https://discord.gg/Aion2Global)
- [A2Tools.app](https://a2tools.app)

### Kendi sayacınızı mı geliştiriyorsunuz?

Sayacınız da savaş kayıtlarını [a2tools.app](https://a2tools.app/logs) sitesine yükleyebilir. Site kayıtları saklar, her biri için bir paylaşım bağlantısı oluşturur ve bunları sıralama tablolarına ve istatistiklere dahil eder. Kendi sayacınızı bağlamak için [Discord’a](https://discord.gg/Aion2Global) katılın ve **#a2tools-app** kanalına yazın.

## Destek

Teşekkür etmek ve yeni proje ve özelliklere katkıda bulunmak için bağış yapabilirsiniz!

- <img src="wechat.png" width="150">
- ☕ [Ko-fi üzerinden destek olun](https://ko-fi.com/hiddencube)
- ☕ [Afdian üzerinden destek olun](https://afdian.com/a/hiddencube)
- 🅿️ [PayPal ile bağış yapın](https://www.paypal.me/taengoo)
- 🎁 [Kripto para ile bağış yapın](https://nowpayments.io/donation/thehiddencube)
- **BTC**: `1GexKhgVZPYRqpfCKydXLoNUXRRRUoAUwT`
- **ETH**: `0x38F0bc371A563A24eCa6034cFf77eB6173c7e3e7`
- **USDC**: `0xA9571Fc95666350f6DFFB8Fb80ee27eE7db46b56`

## Kod imzalama politikası

Ücretsiz kod imzalama hizmetini [SignPath.io](https://about.signpath.io), sertifikayı ise [SignPath Foundation](https://signpath.org) sağlar.

Windows kurulum dosyası ve içindeki program imzalanır. GitHub Actions, bu depodaki kaynak kodu bir sürüm etiketinden alarak GitHub’ın barındırdığı çalıştırıcılarda derler ([windows-release.yml](.github/workflows/windows-release.yml)). Yalnızca bu derlemenin çıktısı imzalanmak üzere gönderilir ([imzalanan dosyalar](.signpath/artifact-configuration.xml)). Başka bir ortamda derlenen çıktılar imzalanmaz.

Ekip rolleri

- Yazarlar (ek inceleme olmadan commit oluşturabilir): [taengu](https://github.com/taengu)
- İnceleyenler (pull request gibi dışarıdan gelen katkıları inceler): [taengu](https://github.com/taengu)
- Onaylayanlar (her imzalama talebini onaylar): [taengu](https://github.com/taengu)

Sayaç bazı verileri a2tools.app’e gönderir. [Gizlilik politikası](docs/PRIVACY.md), hangi verilerin gönderildiğini ve her bir veri paylaşımını kapatmak için Ayarlar → Gizlilik bölümünde hangi ayarı kullanabileceğinizi açıklar.

## Lisans

[GPL-3.0](LICENSE)

### Daevalog’dan alınan düzeltmeler

Paket ayrıştırma ve veri depolamayla ilgili bazı düzeltmeler, Seralth’ın GPL-3.0 lisanslı A2Tools DPS Meter fork'u [Daevalog’dan](https://github.com/Seralth/Daevalog) alınmıştır. Her düzeltmenin commit yazarı Seralth’tır ve `Ported-from:` satırında özgün commit belirtilir. Buff ve Debuff ayrıştırıcısı (`src-tauri/src/capture/abnormal.rs`) ve veri tabloları da (`src/data/abnormals.json`, `src/data/i18n/abnormals/`) Daevalog’dan alınmıştır.

### Yazı tipleri

Sayaç aşağıdaki yazı tipleriyle birlikte gelir. Her biri SIL Open Font License 1.1 ile lisanslanmıştır.

- Noto Sans SC: [public/vendor/fonts/noto-sans-sc/LICENSE](public/vendor/fonts/noto-sans-sc/LICENSE)
- Noto Sans TC: [public/vendor/fonts/noto-sans-tc/LICENSE](public/vendor/fonts/noto-sans-tc/LICENSE)
- Pretendard: [public/vendor/fonts/pretendard/LICENSE](public/vendor/fonts/pretendard/LICENSE)
