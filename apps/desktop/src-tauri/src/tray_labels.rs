// SPDX-License-Identifier: GPL-3.0-or-later

//! Tray menu translations. Every language is a `const` built through
//! [`checked`], so an empty label or a malformed progress template fails to
//! compile, and the exhaustive match in [`labels`] requires every language.

use crate::tray::TrayLanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrayLabels {
    pub(crate) service_start: &'static str,
    pub(crate) service_stop: &'static str,
    pub(crate) mcp_start: &'static str,
    pub(crate) mcp_stop: &'static str,
    pub(crate) copy_mcp_config: &'static str,
    pub(crate) mode: &'static str,
    pub(crate) mode_rule: &'static str,
    pub(crate) mode_global: &'static str,
    pub(crate) mode_direct: &'static str,
    pub(crate) nodes: &'static str,
    pub(crate) subs: &'static str,
    pub(crate) copy_cli_proxy: &'static str,
    pub(crate) open_cli_proxy: &'static str,
    pub(crate) show: &'static str,
    pub(crate) quit: &'static str,
    /// Delay test button of a node page: the top page (each group's current
    /// exit, or every node on a flat profile) and a group page (the group's
    /// members) carry the same label.
    pub(crate) delay_test: &'static str,
    /// Template of the button of the page whose test is in flight; the two
    /// `{}` are the probe in flight and the total.
    pub(crate) delay_progress: &'static str,
    /// Suffix of a row whose probe failed.
    pub(crate) delay_failed: &'static str,
    /// Unit a measured delay carries (`ms` in most languages). Kept short: it
    /// sits in a menu row next to the node name.
    pub(crate) delay_unit: &'static str,
}

impl TrayLabels {
    /// The switch names the action it performs, like the Home power button.
    pub(crate) fn service(self, engaged: bool) -> &'static str {
        if engaged {
            self.service_stop
        } else {
            self.service_start
        }
    }

    pub(crate) fn mcp(self, enabled: bool) -> &'static str {
        if enabled {
            self.mcp_stop
        } else {
            self.mcp_start
        }
    }

    /// Text of the button whose page has a test in flight, filled from `delay_progress`.
    pub(crate) fn delay_progress_text(self, index: usize, total: usize) -> String {
        self.delay_progress
            .replacen("{}", &index.to_string(), 1)
            .replacen("{}", &total.to_string(), 1)
    }
}

pub(crate) const fn labels(language: TrayLanguage) -> TrayLabels {
    match language {
        TrayLanguage::Zh => ZH,
        TrayLanguage::ZhTw => ZH_TW,
        TrayLanguage::En => EN,
        TrayLanguage::Ru => RU,
        TrayLanguage::Ja => JA,
        TrayLanguage::Fa => FA,
        TrayLanguage::Ar => AR,
        TrayLanguage::Ko => KO,
        TrayLanguage::Tr => TR,
        TrayLanguage::Vi => VI,
        TrayLanguage::Id => ID,
        TrayLanguage::Es => ES,
        TrayLanguage::De => DE,
        TrayLanguage::Fr => FR,
        TrayLanguage::PtBr => PT_BR,
        TrayLanguage::Uk => UK,
    }
}

const fn count(haystack: &str, needle: &str) -> usize {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    let mut found = 0;
    let mut i = 0;
    while i + n.len() <= h.len() {
        let mut j = 0;
        while j < n.len() && h[i + j] == n[j] {
            j += 1;
        }
        if j == n.len() {
            found += 1;
            i += n.len();
        } else {
            i += 1;
        }
    }
    found
}

const fn checked(labels: TrayLabels) -> TrayLabels {
    let texts = [
        labels.service_start,
        labels.service_stop,
        labels.mcp_start,
        labels.mcp_stop,
        labels.copy_mcp_config,
        labels.mode,
        labels.mode_rule,
        labels.mode_global,
        labels.mode_direct,
        labels.nodes,
        labels.subs,
        labels.copy_cli_proxy,
        labels.open_cli_proxy,
        labels.show,
        labels.quit,
        labels.delay_test,
        labels.delay_progress,
        labels.delay_failed,
        labels.delay_unit,
    ];
    let mut i = 0;
    while i < texts.len() {
        assert!(!texts[i].is_empty(), "empty tray label");
        i += 1;
    }
    assert!(
        count(labels.delay_progress, "{}") == 2 && count(labels.delay_progress, "{}/{}") == 1,
        "delay_progress must hold exactly one index/total placeholder pair"
    );
    labels
}

const ZH: TrayLabels = checked(TrayLabels {
    service_start: "启动代理服务",
    service_stop: "停止代理服务",
    mcp_start: "启动 MCP 服务",
    mcp_stop: "关闭 MCP 服务",
    copy_mcp_config: "复制 MCP 配置",
    mode: "代理模式",
    mode_rule: "规则",
    mode_global: "全局",
    mode_direct: "直连",
    nodes: "节点",
    subs: "订阅",
    copy_cli_proxy: "复制代理命令",
    open_cli_proxy: "打开代理终端",
    show: "显示",
    quit: "退出",
    delay_test: "延迟测试",
    delay_progress: "延迟测试中 {}/{}",
    delay_failed: "失败",
    delay_unit: "毫秒",
});

const ZH_TW: TrayLabels = checked(TrayLabels {
    service_start: "啟動代理服務",
    service_stop: "停止代理服務",
    mcp_start: "啟動 MCP 服務",
    mcp_stop: "關閉 MCP 服務",
    copy_mcp_config: "複製 MCP 設定",
    mode: "代理模式",
    mode_rule: "規則",
    mode_global: "全域",
    mode_direct: "直連",
    nodes: "節點",
    subs: "訂閱",
    copy_cli_proxy: "複製代理指令",
    open_cli_proxy: "開啟代理終端機",
    show: "顯示",
    quit: "結束",
    delay_test: "延遲測試",
    delay_progress: "延遲測試中 {}/{}",
    delay_failed: "失敗",
    delay_unit: "毫秒",
});

const EN: TrayLabels = checked(TrayLabels {
    service_start: "Start Proxy Service",
    service_stop: "Stop Proxy Service",
    mcp_start: "Start MCP Service",
    mcp_stop: "Stop MCP Service",
    copy_mcp_config: "Copy MCP Configuration",
    mode: "Proxy Mode",
    mode_rule: "Rule",
    mode_global: "Global",
    mode_direct: "Direct",
    nodes: "Nodes",
    subs: "Subscriptions",
    copy_cli_proxy: "Copy Proxy Command",
    open_cli_proxy: "Open Proxy Terminal",
    show: "Show",
    quit: "Quit",
    delay_test: "Test Delay",
    delay_progress: "Testing {}/{}",
    delay_failed: "Failed",
    delay_unit: "ms",
});

const RU: TrayLabels = checked(TrayLabels {
    service_start: "Запустить прокси",
    service_stop: "Остановить прокси",
    mcp_start: "Запустить MCP",
    mcp_stop: "Остановить MCP",
    copy_mcp_config: "Копировать конфиг MCP",
    mode: "Режим прокси",
    mode_rule: "Правила",
    mode_global: "Глобальный",
    mode_direct: "Напрямую",
    nodes: "Узлы",
    subs: "Подписки",
    copy_cli_proxy: "Копировать команду прокси",
    open_cli_proxy: "Открыть терминал с прокси",
    show: "Показать",
    quit: "Выход",
    delay_test: "Тест задержки",
    delay_progress: "Тест {}/{}",
    delay_failed: "Ошибка",
    delay_unit: "мс",
});

const JA: TrayLabels = checked(TrayLabels {
    service_start: "プロキシを開始",
    service_stop: "プロキシを停止",
    mcp_start: "MCP サービスを開始",
    mcp_stop: "MCP サービスを停止",
    copy_mcp_config: "MCP 設定をコピー",
    mode: "プロキシモード",
    mode_rule: "ルール",
    mode_global: "グローバル",
    mode_direct: "ダイレクト",
    nodes: "ノード",
    subs: "サブスクリプション",
    copy_cli_proxy: "プロキシコマンドをコピー",
    open_cli_proxy: "プロキシ端末を開く",
    show: "表示",
    quit: "終了",
    delay_test: "遅延テスト",
    delay_progress: "テスト中 {}/{}",
    delay_failed: "失敗",
    delay_unit: "ミリ秒",
});

const FA: TrayLabels = checked(TrayLabels {
    service_start: "شروع سرویس پروکسی",
    service_stop: "توقف سرویس پروکسی",
    mcp_start: "شروع سرویس MCP",
    mcp_stop: "توقف سرویس MCP",
    copy_mcp_config: "کپی پیکربندی MCP",
    mode: "حالت پروکسی",
    mode_rule: "قانون",
    mode_global: "سراسری",
    mode_direct: "مستقیم",
    nodes: "نودها",
    subs: "اشتراک‌ها",
    copy_cli_proxy: "کپی دستور پروکسی",
    open_cli_proxy: "باز کردن ترمینال پروکسی",
    show: "نمایش",
    quit: "خروج",
    delay_test: "تست تاخیر",
    delay_progress: "در حال تست {}/{}",
    delay_failed: "ناموفق",
    delay_unit: "م‌ث",
});

const AR: TrayLabels = checked(TrayLabels {
    service_start: "تشغيل خدمة البروكسي",
    service_stop: "إيقاف خدمة البروكسي",
    mcp_start: "تشغيل خدمة MCP",
    mcp_stop: "إيقاف خدمة MCP",
    copy_mcp_config: "نسخ إعدادات MCP",
    mode: "وضع البروكسي",
    mode_rule: "القواعد",
    mode_global: "شامل",
    mode_direct: "مباشر",
    nodes: "العقد",
    subs: "الاشتراكات",
    copy_cli_proxy: "نسخ أمر البروكسي",
    open_cli_proxy: "فتح طرفية البروكسي",
    show: "إظهار",
    quit: "إنهاء",
    delay_test: "اختبار التأخير",
    delay_progress: "جارٍ الاختبار {}/{}",
    delay_failed: "فشل",
    delay_unit: "م.ث",
});

const KO: TrayLabels = checked(TrayLabels {
    service_start: "프록시 서비스 시작",
    service_stop: "프록시 서비스 중지",
    mcp_start: "MCP 서비스 시작",
    mcp_stop: "MCP 서비스 중지",
    copy_mcp_config: "MCP 설정 복사",
    mode: "프록시 모드",
    mode_rule: "규칙",
    mode_global: "글로벌",
    mode_direct: "직접 연결",
    nodes: "노드",
    subs: "구독",
    copy_cli_proxy: "프록시 명령 복사",
    open_cli_proxy: "프록시 터미널 열기",
    show: "표시",
    quit: "종료",
    delay_test: "지연 테스트",
    delay_progress: "테스트 중 {}/{}",
    delay_failed: "실패",
    delay_unit: "밀리초",
});

const TR: TrayLabels = checked(TrayLabels {
    service_start: "Proxy Hizmetini Başlat",
    service_stop: "Proxy Hizmetini Durdur",
    mcp_start: "MCP Hizmetini Başlat",
    mcp_stop: "MCP Hizmetini Durdur",
    copy_mcp_config: "MCP Yapılandırmasını Kopyala",
    mode: "Proxy Modu",
    mode_rule: "Kural",
    mode_global: "Genel",
    mode_direct: "Doğrudan",
    nodes: "Düğümler",
    subs: "Abonelikler",
    copy_cli_proxy: "Proxy Komutunu Kopyala",
    open_cli_proxy: "Proxy Terminalini Aç",
    show: "Göster",
    quit: "Çıkış",
    delay_test: "Gecikme Testi",
    delay_progress: "Test ediliyor {}/{}",
    delay_failed: "Başarısız",
    delay_unit: "ms",
});

const VI: TrayLabels = checked(TrayLabels {
    service_start: "Bật dịch vụ Proxy",
    service_stop: "Tắt dịch vụ Proxy",
    mcp_start: "Bật dịch vụ MCP",
    mcp_stop: "Tắt dịch vụ MCP",
    copy_mcp_config: "Sao chép cấu hình MCP",
    mode: "Chế độ Proxy",
    mode_rule: "Quy tắc",
    mode_global: "Toàn cục",
    mode_direct: "Trực tiếp",
    nodes: "Máy chủ",
    subs: "Gói đăng ký",
    copy_cli_proxy: "Sao chép lệnh Proxy",
    open_cli_proxy: "Mở Terminal có Proxy",
    show: "Hiển thị",
    quit: "Thoát",
    delay_test: "Kiểm tra độ trễ",
    delay_progress: "Đang kiểm tra {}/{}",
    delay_failed: "Thất bại",
    delay_unit: "ms",
});

const ID: TrayLabels = checked(TrayLabels {
    service_start: "Mulai Layanan Proxy",
    service_stop: "Hentikan Layanan Proxy",
    mcp_start: "Mulai Layanan MCP",
    mcp_stop: "Hentikan Layanan MCP",
    copy_mcp_config: "Salin Konfigurasi MCP",
    mode: "Mode Proxy",
    mode_rule: "Aturan",
    mode_global: "Global",
    mode_direct: "Langsung",
    nodes: "Node",
    subs: "Langganan",
    copy_cli_proxy: "Salin Perintah Proxy",
    open_cli_proxy: "Buka Terminal Proxy",
    show: "Tampilkan",
    quit: "Keluar",
    delay_test: "Uji Latensi",
    delay_progress: "Menguji {}/{}",
    delay_failed: "Gagal",
    delay_unit: "ms",
});

const ES: TrayLabels = checked(TrayLabels {
    service_start: "Iniciar servicio proxy",
    service_stop: "Detener servicio proxy",
    mcp_start: "Iniciar servicio MCP",
    mcp_stop: "Detener servicio MCP",
    copy_mcp_config: "Copiar configuración MCP",
    mode: "Modo proxy",
    mode_rule: "Reglas",
    mode_global: "Global",
    mode_direct: "Directo",
    nodes: "Nodos",
    subs: "Suscripciones",
    copy_cli_proxy: "Copiar comando proxy",
    open_cli_proxy: "Abrir terminal con proxy",
    show: "Mostrar",
    quit: "Salir",
    delay_test: "Probar latencia",
    delay_progress: "Probando {}/{}",
    delay_failed: "Error",
    delay_unit: "ms",
});

const DE: TrayLabels = checked(TrayLabels {
    service_start: "Proxy-Dienst starten",
    service_stop: "Proxy-Dienst stoppen",
    mcp_start: "MCP-Dienst starten",
    mcp_stop: "MCP-Dienst stoppen",
    copy_mcp_config: "MCP-Konfiguration kopieren",
    mode: "Proxy-Modus",
    mode_rule: "Regeln",
    mode_global: "Global",
    mode_direct: "Direkt",
    nodes: "Knoten",
    subs: "Abonnements",
    copy_cli_proxy: "Proxy-Befehl kopieren",
    open_cli_proxy: "Proxy-Terminal öffnen",
    show: "Anzeigen",
    quit: "Beenden",
    delay_test: "Latenz testen",
    delay_progress: "Teste {}/{}",
    delay_failed: "Fehlgeschlagen",
    delay_unit: "ms",
});

const FR: TrayLabels = checked(TrayLabels {
    service_start: "Démarrer le proxy",
    service_stop: "Arrêter le proxy",
    mcp_start: "Démarrer MCP",
    mcp_stop: "Arrêter MCP",
    copy_mcp_config: "Copier la config MCP",
    mode: "Mode proxy",
    mode_rule: "Règles",
    mode_global: "Global",
    mode_direct: "Direct",
    nodes: "Nœuds",
    subs: "Abonnements",
    copy_cli_proxy: "Copier la commande proxy",
    open_cli_proxy: "Ouvrir le terminal proxy",
    show: "Afficher",
    quit: "Quitter",
    delay_test: "Tester la latence",
    delay_progress: "Test {}/{}",
    delay_failed: "Échec",
    delay_unit: "ms",
});

const PT_BR: TrayLabels = checked(TrayLabels {
    service_start: "Iniciar serviço proxy",
    service_stop: "Parar serviço proxy",
    mcp_start: "Iniciar serviço MCP",
    mcp_stop: "Parar serviço MCP",
    copy_mcp_config: "Copiar configuração MCP",
    mode: "Modo proxy",
    mode_rule: "Regras",
    mode_global: "Global",
    mode_direct: "Direto",
    nodes: "Nós",
    subs: "Assinaturas",
    copy_cli_proxy: "Copiar comando proxy",
    open_cli_proxy: "Abrir terminal com proxy",
    show: "Mostrar",
    quit: "Sair",
    delay_test: "Testar latência",
    delay_progress: "Testando {}/{}",
    delay_failed: "Falhou",
    delay_unit: "ms",
});

const UK: TrayLabels = checked(TrayLabels {
    service_start: "Запустити проксі",
    service_stop: "Зупинити проксі",
    mcp_start: "Запустити MCP",
    mcp_stop: "Зупинити MCP",
    copy_mcp_config: "Копіювати конфіг MCP",
    mode: "Режим проксі",
    mode_rule: "Правила",
    mode_global: "Глобальний",
    mode_direct: "Напряму",
    nodes: "Вузли",
    subs: "Підписки",
    copy_cli_proxy: "Копіювати команду проксі",
    open_cli_proxy: "Відкрити термінал із проксі",
    show: "Показати",
    quit: "Вийти",
    delay_test: "Тест затримки",
    delay_progress: "Тест {}/{}",
    delay_failed: "Помилка",
    delay_unit: "мс",
});
