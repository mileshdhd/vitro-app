//! Every sentence the program shows, in Russian and in English.
use crate::config::Lang;
use vitro_core::client::ConnectError;
use vitro_core::crypto::HsError;
use vitro_core::devices::card_code;
use vitro_core::hostsvc::Question;
use vitro_core::relay::RelayError;

macro_rules! texts {
    ($($name:ident: $ru:literal, $en:literal;)*) => {
        // Some sentences belong to the Windows service only.
        #[cfg_attr(not(windows), allow(dead_code))]
        pub struct Tr { $(pub $name: &'static str,)* }
        pub const RU: Tr = Tr { $($name: $ru,)* };
        pub const EN: Tr = Tr { $($name: $en,)* };
    };
}

texts! {
    tagline: "удалённый доступ", "remote desktop";
    to_light: "Светлая тема", "Light theme";
    to_dark: "Тёмная тема", "Dark theme";

    // This computer.
    this_computer: "Этот компьютер", "This computer";
    code: "Код", "Code";
    password: "Пароль", "Password";
    copy: "Скопировать", "Copy";
    copied: "Скопировано", "Copied";
    new_password: "Новый пароль", "New password";
    checking: "Проверяю связь…", "Checking the connection…";
    permanent_in_use: "постоянный пароль", "permanent password";
    one_time_note: "после каждого сеанса новый", "a new one after every session";
    what_to_do: "Что с этим делать", "What to do about it";

    auto_p2p: "Авто-P2P", "Auto-P2P";
    direct_item: "Vitro Direct · без посредников", "Vitro Direct · peer to peer";
    direct_dual: "Прямой код · IPv4 и IPv6", "Direct code · IPv4 and IPv6";
    direct_dual_hint: "Скопируйте код целиком. Vitro попробует оба адреса и выберет первый ответивший. Посредников нет.", "Copy the entire code. Vitro tries both addresses and uses the first to respond. No relay.";
    direct_offer: "Показать мой экран по коду друга", "Share my screen using a friend’s code";
    direct_lan: "Код только для общей сети", "Same network only";
    direct_check: "Локальный код уже работает. Проверяю интернет через роутер…", "The local code is available. Checking the router for Internet access…";
    direct_shared: "У роутера внутренний адрес: провайдер не пропускает входящие подключения по IPv4. Если прямой интернет-код есть у друга, введите его справа. Без открытого порта между разными сетями работает только отдельный режим «Авто-P2P».", "The router has a private address, so the provider lets no inbound IPv4 connection through. If your friend has a direct Internet code, enter it on the right. Without an open port, only the separate Auto-P2P mode works between networks.";
    direct_reverse: "Входящий порт из интернета не найден. Чтобы друг из другой сети вошёл напрямую, откройте порт на роутере: включите UPnP или пробросьте порт вручную. Если порт открыт у друга, введите его код справа.", "No inbound Internet port was found. For a direct connection from another network, open the port on the router with UPnP or manual forwarding. If the port of your friend is open, enter their code on the right.";
    direct_lan_error: "Этот код работает только в общей сети. Между разными сетями напрямую можно соединиться, когда хотя бы у одного из вас есть прямой интернет-код. Иначе нужен отдельный режим «Авто-P2P».", "That is a LAN code. Between networks, a direct connection needs a direct Internet code on at least one side. Otherwise use the separate Auto-P2P mode.";
    direct_error: "Нет прямой связи. Проверьте свежий код и входящий порт. Если вход доступен только у вас, передайте свой код другу и попросите его выбрать «Показать мой экран».", "No direct connection. Verify the current code and the incoming port. If only you can accept connections, give your friend your code and ask them to select Share my screen.";
    direct_numeric: "Для Vitro Direct нужен прямой код или IP-адрес. Каталоги, DNS и ретрансляторы выключены.", "Vitro Direct requires a direct code or IP address. Directories, DNS and relays are off.";
    direct_service: "Служба Windows", "Windows service";
    direct_unavailable: "Для комнаты нужен работающий приём Vitro Direct. Проверьте настройки сети и состояние службы.", "Vitro Direct must be listening to start a room. Check the network settings and service status.";
    direct_manual: "Для окна выберите порт, отличный от порта службы Windows. Укажите тот же порт при ручном пробросе на роутере.", "Choose a port different from the Windows service port for this window. Forward that same port on your router.";
    accept_incoming: "Принимать подключения", "Accept incoming connections";
    outgoing_mode: "Только исходящие", "Outgoing only";
    outgoing_desc: "Входящие подключения закрыты. Чтобы подключиться к другу, введите его код и пароль.", "Incoming connections are off. Enter your friend’s code and password to connect to them.";
    receiver_service: "Входящие подключения обслуживает отдельная служба Vitro для Windows.", "The separate Vitro Windows service manages incoming connections.";
    window_receiver: "Код и пароль относятся к открытому окну Vitro. Служба Windows работает отдельно.", "This code and password belong to this Vitro window. The Windows service runs separately.";
    p2p_wait: "Получаю код для подключения", "Getting your connection code";
    p2p_ready: "Можно подключаться через интернет", "Ready for Internet connections";
    p2p_share: "Передайте другу код и пароль. Подтвердите его запрос.", "Give your friend the code and password, then approve their request.";
    p2p_retry: "Пробую ещё раз…", "Retrying…";
    p2p_offline: "Нет связи со службой iroh", "Cannot reach iroh";
    p2p_other: "Vitro повторит попытку. Для входа по прямому коду выключите «Авто-P2P».", "Vitro will retry. Turn off Auto-P2P to receive direct connections by address.";
    path_direct: "Напрямую", "Direct";
    path_relay: "Через сервер", "Relayed";
    path_pending: "Поиск пути…", "Connecting…";
    err_p2p: "Друг не ответил. Проверьте код и убедитесь, что у друга открыта Vitro, включён «Авто-P2P» и горит зелёный индикатор.", "No response. Check the code. Your friend should have Vitro open with Auto-P2P enabled and a green indicator.";
    ask_p2p: "Введён верный пароль. Разрешить управление через «Авто-P2P»?", "Correct password. Allow remote control over Auto-P2P?";
    st_checking: "Проверяю прямое подключение", "Checking direct connectivity";
    st_internet: "Прямое подключение", "Direct connection";
    net_lan: "Локальная сеть", "Local network";
    net_other: "Адаптер", "Adapter";
    st_radmin: "Сервер запущен · Radmin VPN", "Server running · Radmin VPN";
    st_radmin_desc: "Подключитесь к одной сети в Radmin VPN. Передайте другу этот код и пароль.", "Join the same network in Radmin VPN. Share this code and password with your friend.";
    st_local: "Сервер запущен · локальная сеть", "Server running · local network";
    st_local_desc: "Этот код работает в одной локальной сети. Для связи через интернет возьмите интернет-код или включите «Авто-P2P».", "Use this code on the same LAN. For other networks use an Internet code or enable Auto-P2P.";
    st_adapter: "Сервер запущен · сетевой адаптер", "Server running · network adapter";
    st_adapter_desc: "Оба компьютера должны находиться в этой сети.", "Both computers must be on this network.";
    st_failed: "Не удалось запустить сервер TCP", "TCP server could not start";
    st_failed_desc: "Не удалось открыть порт. Проверьте настройки связи.", "Could not open a port. Check Network settings.";
    st_other_port: "Порт {} недоступен. В коде уже указан запасной порт.", "Port {} is unavailable. The code already uses the fallback port.";
    control_mode: "Управление компьютером", "Control computer";
    team_mode: "Командная работа", "Teamwork";
    team_host: "Создать комнату", "Create room";
    team_guest: "Войти в комнату", "Join room";
    team_pass: "Пароль комнаты", "Room password";
    team_name: "Ваше имя в команде", "Your team name";
    team_help: "Укажите своё имя. Создайте комнату для шести гостей или введите код и пароль комнаты друга.", "Enter your name. Create a room for six guests or enter a friend’s room code and password.";
    ask_team: "«{}» хочет войти в комнату. Разрешить вход?", "“{}” wants to join the room. Allow entry?";
    team_ended: "Соединение с комнатой закрыто.", "Disconnected from the room.";
    share_mode: "Показать мой экран", "Share my screen";
    share_warning: "Друг сможет видеть экран и управлять вашим компьютером. Введите его код и пароль.", "Your friend will see and control this computer. Enter their code and password.";
    grant: "Передать управление", "Allow remote control";
    outgoing_only: "Можно подключиться к другу", "You can connect to a friend";
    no_public_code: "Попросите у друга код и пароль. По ним можно как управлять его компьютером, так и показать ему свой экран.", "Ask for your friend’s code and password to control their computer or share your screen.";
    show_lan: "Показать код локальной сети", "Show LAN code";
    double_nat: "Внешний адрес роутера находится во внутренней сети. Для прямого подключения по адресу может понадобиться проброс на двух роутерах.", "The external router address is private. Direct connections by address may need forwarding on two routers.";
    net_ipv6: "Интернет напрямую · IPv6", "Direct Internet · IPv6";
    via_ipv6: "Скопируйте код для друга с IPv6. Входящий TCP-порт должен быть доступен на роутере и компьютере.", "Copy the code for a peer with IPv6. The router and computer must allow incoming TCP.";
    direct_desc: "Для «Авто-P2P» ничего настраивать не нужно. Параметры ниже относятся к прямым подключениям по адресу и порту.", "Auto-P2P requires no setup. The settings below apply to direct connections by address and port.";
    external_hint: "Внешний IPv4 или IPv4 с портом", "Public IPv4 or IPv4 with port";
    external_invalid: "Нужен внешний IPv4 самого верхнего роутера.", "Use the public IPv4 of the outermost router.";
    net_internet: "Интернет напрямую", "Direct Internet";
    via_upnp: "Роутер выделил временный порт. Передайте другу код и пароль. Доступность извне зависит от настроек сети.", "Your router assigned a temporary port. Share your code and password. Reachability depends on your network.";
    via_manual: "Работает через порт, который вы пробросили на роутере.", "Works through the port you forwarded on the router.";
    via_direct: "Этот компьютер имеет внешний адрес. Передайте другу код и пароль. Проверьте, что доступен входящий TCP-порт.", "This computer has a public address. Share your code and password. Check that its TCP port is reachable.";
    st_lan: "Нет прямого входящего адреса", "No incoming Internet address";
    why_no_help: "Роутер не выделил порт. Включите «Авто-P2P» на обоих компьютерах или введите код друга.", "No port assigned. Enable Auto-P2P on both computers or enter your friend’s code.";
    why_refused: "Роутер отклонил запрос. Включите «Авто-P2P» на обоих компьютерах или введите код друга.", "The router declined. Enable Auto-P2P on both computers or enter your friend’s code.";
    why_shared: "У роутера внутренний адрес. Для связи через интернет включите «Авто-P2P» на обоих компьютерах.", "Your router has a private address. Enable Auto-P2P on both computers to connect over the Internet.";
    st_silent: "Служба не отвечает", "The service does not answer";
    st_silent_desc: "Служба Vitro установлена, но не сообщает о себе: подключиться сюда сейчас, скорее всего, нельзя. В расширенных настройках её можно удалить или передать ей настройки заново.",
        "The Vitro service is set up but tells nothing about itself: most likely nobody can connect here right now. In the advanced settings it can be removed or given its settings again.";
    st_private: "Подключения принимает служба Vitro", "The Vitro service takes the connections";
    st_private_desc: "Как сюда подключиться, видно в учётной записи, из которой служба установлена.",
        "How to connect here is shown in the account the service was set up from.";
    st_offline: "Нет сети", "No network";
    st_offline_desc: "Компьютер не подключён к сети.", "The computer is not connected to a network.";

    ask_text: "Запрос на подключение с адреса {}. Разрешить?", "A request to connect from {}. Allow it?";
    ask_text_server: "Запрос на подключение через сервер связи. Разрешить?", "A request to connect through the rendezvous server. Allow it?";
    ask_internet: "С компьютера {} предлагают показать экран. Принять управление?", "The computer at {} is offering its screen. Accept control?";
    ask_device: "Сверьте код {} на телефоне.\nРазрешить управление ПК сейчас и при следующих входах без запроса?",
        "Check that {} matches the code on your phone.\nAllow control of this PC now and on future connections without asking?";
    trust_phone: "Доверять", "Trust";
    ask_way_p2p: "через «Авто-P2P»", "over Auto-P2P";
    ask_way_address: "адрес {}", "address {}";
    ask_computer: "Введён верный пароль. Разрешить управление этим ПК?", "Correct password. Allow control of this PC?";
    ask_computer_always: "Разрешить управление этим ПК? «Всегда разрешать»: дальше без вопроса.",
        "Allow control of this PC? “Always allow”: no question from now on.";
    via_server: "через сервер связи", "through the rendezvous server";
    allow: "Разрешить", "Allow";
    allow_always: "Всегда разрешать", "Always allow";
    decline: "Отклонить", "Decline";
    active_text: "Сейчас подключён: {}", "Connected now: {}";
    end_session: "Завершить", "End";

    // Connecting to another computer.
    connect_title: "Подключиться к другому", "Connect to another";
    their_code: "Код другого компьютера", "Other computer’s code";
    code_hint: "Код или IP-адрес", "Code or IP address";
    pass_hint: "Пароль с того компьютера", "Password shown on that computer";
    show_pass: "Показать пароль", "Show the password";
    hide_pass: "Скрыть пароль", "Hide the password";
    connect: "Подключиться", "Connect";
    connecting: "Подключаюсь…", "Connecting…";
    own_code_asked: "Код этого компьютера: {}. Друг с Vitro 0.12 видит его в запросе и может сверить с вами.",
        "The code of this computer: {}. A friend with Vitro 0.12 sees it in the request and can compare it with you.";
    cancel: "Отмена", "Cancel";
    remember_pass: "Запомнить пароль", "Remember the password";
    remember_pass_hint: "Пароль останется на этом компьютере, зашифрованный для вашей учётной записи Windows. Тогда недавний компьютер открывается одним щелчком. Имеет смысл для постоянного пароля: одноразовый после каждого сеанса другой.",
        "The password stays on this computer, encrypted for your Windows account. A recent computer then opens with one click. It makes sense for a permanent password: a one-time one changes after every session.";
    recent_remove: "Убрать из списка", "Remove from the list";
    recent_forget: "Забыть пароль", "Forget the password";
    recent_hint: "Подставить код, пароль ввести вручную", "Fill in the code; the password is typed by hand";
    recent_hint_kept: "Подключиться", "Connect";
    ago_now: "только что", "just now";
    ago_min: "{} мин назад", "{} min ago";
    ago_hours: "{} ч назад", "{} h ago";
    ago_yesterday: "вчера", "yesterday";
    ago_days: "{} дн назад", "{} d ago";

    step1: "Запустите Vitro на обоих компьютерах.", "Start Vitro on both computers.";
    step2: "Введите код и пароль с экрана друга.", "Enter the code and password shown on your friend’s screen.";
    step3: "Нажмите «Подключиться». Другу нужно разрешить доступ.", "Click Connect. Your friend needs to approve access.";

    show_advanced: "Показать расширенные настройки", "Show advanced settings";
    hide_advanced: "Скрыть расширенные настройки", "Hide advanced settings";

    // Settings: access.
    sec_access: "Доступ к этому компьютеру", "Access to this computer";
    permanent: "Постоянный пароль", "Permanent password";
    permanent_desc: "Заменяет одноразовый пароль, который меняется после каждого сеанса и раз в сутки.", "Replaces the one-time password that changes after each session and daily.";
    permanent_hint: "Не короче 10 знаков", "At least 10 characters";
    permanent_generate: "Придумать надёжный пароль", "Make up a strong password";
    permanent_generated: "Запишите его: программа хранит только отпечаток и больше его не покажет.",
        "Write it down: the program keeps only a fingerprint and will not show it again.";
    permanent_written: "Записал", "Written down";
    locked_while_connected: "Пока к этому компьютеру кто-то подключён, эти настройки изменить нельзя.",
        "These settings cannot be changed while someone is connected to this computer.";
    set: "Задать", "Set";
    permanent_set: "Пароль задан", "The password is set";
    remove: "Убрать", "Remove";
    trusted_phones: "Доверенные телефоны", "Trusted phones";
    phones_need_password: "Чтобы добавить телефон Android, сначала задайте постоянный пароль в этом окне.", "Set a permanent password in this window before adding an Android phone.";
    phones_empty: "Список пуст. При подключении с Android сверьте код на двух устройствах и нажмите «Доверять» на ПК.", "No trusted phones yet. When connecting from Android, compare the codes on both devices and click Trust on this PC.";
    phones_desc: "Доверенный телефон может управлять ПК по постоянному паролю без повторного подтверждения. Это действует только в приложении Vitro.",
        "A trusted phone can control this PC with the permanent password without asking again. This applies only in the Vitro app.";
    revoke_phone: "Отозвать", "Revoke";
    phone_revoked: "Телефон {} удалён из доверенных.", "Removed {} from trusted phones.";
    phone_revoke_failed: "Не удалось отозвать доступ телефона {}. Проверьте список доверенных телефонов.", "Could not revoke access for {}. Check the trusted phones list.";
    code_always: "Постоянный код", "Permanent code";
    code_always_desc: "«Авто-P2P» остаётся включённым после сеанса и перезапуска, поэтому код не меняется. Vitro всё это время на связи со службой iroh.",
        "Auto-P2P stays on after a session and a restart, so the code does not change. Vitro stays in touch with the iroh service all that time.";
    code_always_on: "Включён постоянно: код не меняется.", "Always on: the code does not change.";
    code_always_make: "Сделать код постоянным", "Make this code permanent";
    code_always_runs: "Чтобы не открывать для этого Vitro каждый раз, включите и «Запускать вместе с Windows», и «Значок рядом с часами».",
        "So that you need not open Vitro for this every time, switch on both “Start with Windows” and “Icon beside the clock”.";
    code_always_runs_fix: "Включить оба", "Switch both on";
    code_always_ready: "Код действует, пока компьютер включён, не спит и не заблокирован.",
        "The code works while this computer is on, awake and not locked.";
    n_code_not_kept: "«Постоянный код» выключен: вы выбрали другой способ связи. Включить его снова можно в расширенных настройках.",
        "“Permanent code” is off: you chose another way to connect. You can switch it on again in the advanced settings.";
    computers: "Компьютеры, которые подключались", "Computers that connected";
    computers_desc: "Компьютер с пометкой «Всегда разрешать» входит без вопроса. Постоянный пароль ему всё равно нужен.",
        "A computer marked “Always allow” comes in without a question. It still needs the permanent password.";
    computers_need_password: "Чтобы разрешить компьютеру входить всегда, сначала задайте постоянный пароль.",
        "Set a permanent password first to let a computer in at any time.";
    computers_empty: "Список пуст. Компьютер с Vitro 0.12 появится здесь после первого подключения.",
        "The list is empty. A computer with Vitro 0.12 appears here after its first connection.";
    computers_not_service: "Служба Windows этот список не использует: у неё свой вход по постоянному паролю.",
        "The Windows service does not use this list: it has a door of its own with the permanent password.";
    computer_trusted: "входит без вопроса", "comes in without a question";
    computer_asks: "по запросу", "asks first";
    computer_allowed: "Компьютер {} теперь подключается без вопроса.", "{} now connects without a question.";
    computer_revoked: "Компьютер {} снова будет спрашивать разрешение.", "{} will ask for permission again.";
    computer_failed: "Не удалось изменить доступ компьютера {}. Проверьте список.", "Could not change the access of {}. Check the list.";
    own_code: "Код этого компьютера: {}. Его видят друзья, когда вы подключаетесь к ним.",
        "The code of this computer: {}. Friends see it when you connect to them.";
    permanent_short: "Слишком короткий: нужно хотя бы 10 знаков.", "Too short: at least 10 characters are needed.";
    ask_before: "Подтверждать вход в локальной сети", "Ask for approval on the LAN";
    ask_before_desc: "Запрашивать разрешение и в локальной сети. Через интернет оно нужно всем, кроме доверенных телефонов и компьютеров с пометкой «Всегда разрешать».", "Ask for approval on the LAN too. Over the Internet everyone needs it except trusted phones and computers marked “Always allow”.";
    autostart: "Запускать вместе с Windows", "Start with Windows";
    permanent_common: "Слишком простой: такие пароли пробуют первыми. Возьмите несколько слов подряд или случайные знаки.",
        "Too simple: such passwords are tried first. Use several words in a row or random characters.";
    autostart_desc: "Запускает Vitro при входе в Windows.", "Start Vitro when you sign in to Windows.";
    tray: "Значок рядом с часами", "Icon beside the clock";
    tray_desc: "Закрытое окно не выключает программу: она продолжает ждать подключений, а значок открывает окно и завершает её.",
        "Closing the window does not stop the program: it keeps waiting for connections, and the icon opens the window or quits.";
    service: "Доступ к экрану блокировки", "Access to the lock screen";
    service_desc: "Служба Windows. С ней видны экран блокировки и запросы контроля учётных записей, работают Ctrl+Alt+Del и окна программ, запущенных от имени администратора, а подключиться можно и до входа в систему. Нужен постоянный пароль; установка спросит права администратора. Функция пробная: в первый раз включайте её, пока вы рядом с компьютером.",
        "A Windows service. With it the lock screen and User Account Control prompts are shown, Ctrl+Alt+Del and windows of programs run as administrator work, and you can connect before anyone signs in. It needs a permanent password; setting it up asks for administrator rights. The feature is experimental: switch it on for the first time while you are at the computer.";
    service_install: "Установить", "Set up";
    service_running: "Служба работает: подключения принимает она", "The service is running and takes the connections";
    service_stopped: "Служба установлена, но не запущена", "The service is set up but not running";
    service_differs: "Служба работает с прежними настройками, включая пароль: то, что вы изменили здесь, до неё ещё не дошло.",
        "The service still works with the earlier settings, the password included: what you changed here has not reached it yet.";
    service_update: "Передать службе", "Pass to the service";
    service_needs_password: "Сначала задайте постоянный пароль: служба пускает только по нему.",
        "Set a permanent password first: the service lets in by it alone.";
    service_failed: "Не получилось:", "It did not work:";
    service_err_cancelled: "установка отменена.", "the set-up was cancelled.";
    service_err_copy: "не удалось скопировать программу в Program Files.", "the program could not be copied to Program Files.";
    service_err_settings: "не удалось записать настройки службы.", "the settings of the service could not be written.";
    service_err_register: "Windows не зарегистрировала или не запустила службу.", "Windows did not register or start the service.";
    service_err_other: "код {}.", "code {}.";
    service_password: "пароль, который получила служба", "the password the service was given";
    service_visitor: "Сеанс ведёт служба: завершить его можно на полоске вверху экрана.",
        "The service runs this session: it can be ended on the strip at the top of the screen.";
    service_confirm: "Установить службу Vitro или передать ей новые настройки?\n\nС ней к этому компьютеру можно подключиться по постоянному паролю в любое время, пока компьютер включён: и когда экран заблокирован, и до входа в систему. Подключившийся сможет отвечать на запросы прав администратора.\n\nБудет сделано: копия программы в Program Files, служба Windows с автозапуском, правило брандмауэра для входящих подключений к Vitro, разрешение службам нажимать Ctrl+Alt+Del. Удаление службы всё это отменяет.\n\nЕсли вы не запускали установку сами, нажмите «Нет».",
        "Set up the Vitro service, or pass it new settings?\n\nWith it this computer can be connected to with the permanent password at any time while it is switched on: also when the screen is locked and before anyone signs in. Whoever connects can answer requests for administrator rights.\n\nWhat will be done: a copy of the program in Program Files, a Windows service that starts with the system, a firewall rule for incoming connections to Vitro, permission for services to press Ctrl+Alt+Del. Removing the service undoes all of it.\n\nIf you did not start this yourself, press No.";
    service_about: "Vitro: доступ к этому компьютеру по постоянному паролю, включая экран блокировки и запросы прав администратора.",
        "Vitro: access to this computer with the permanent password, including the lock screen and requests for administrator rights.";
    journal_of_service: "Этот журнал ведёт служба. Очистить его отсюда нельзя; он удаляется вместе со службой.",
        "This journal is kept by the service. It cannot be cleared from here; it goes when the service is removed.";
    security_note: "Связь шифруется от компьютера до компьютера, пароль по сети не передаётся. После нескольких неверных паролей подключения на время блокируются. Каждое подключение и каждая попытка попадают в журнал. Тот, кого вы впустили, может на этом компьютере всё то же, что и человек за его клавиатурой: впускайте только тех, кому доверяете.",
        "The link is encrypted from computer to computer and the password never travels over the network. After several wrong passwords, connections are blocked for a while. Every connection and every attempt goes into the journal. Whoever you let in can do on this computer whatever a person at its keyboard can: let in only people you trust.";

    // Settings: the journal.
    sec_journal: "Журнал подключений", "Connection journal";
    journal_desc: "Кто подключался к этому компьютеру и кто пытался. Записи хранятся только на этом компьютере.",
        "Who connected to this computer and who tried to. The records are kept on this computer only.";
    journal_empty: "Пока никто не подключался.", "Nobody has connected yet.";
    journal_clear: "Очистить журнал", "Clear the journal";
    journal_short: "Журнал", "Journal";
    news_sessions: "Подключений к этому компьютеру с прошлого просмотра: {}.", "Connections to this computer since you last looked: {}.";
    news_last: "Последнее {}: {}.", "The last one {}: {}.";
    news_wrong: "Неверных паролей: {}.", "Wrong passwords: {}.";
    news_ok: "Понятно", "Got it";
    today: "сегодня", "today";
    yesterday: "вчера", "yesterday";
    at_time: "в", "at";
    unit_sec: "с", "s";
    unit_min: "мин", "min";
    unit_hour: "ч", "h";
    unit_b: "Б", "B";
    unit_kb: "КБ", "KB";
    unit_mb: "МБ", "MB";
    unit_gb: "ГБ", "GB";
    j_started: "Подключение: {}", "Connected: {}";
    j_ended: "Сеанс окончен: {}", "Session ended: {}";
    j_wrong: "Неверный пароль: {}", "Wrong password: {}";
    j_declined: "Не разрешено: {}", "Not allowed: {}";
    j_trusted: "Разрешено всегда: {}", "Always allowed: {}";
    j_locked: "Подключения закрыты на {} после неверных паролей", "Connections closed for {} after wrong passwords";
    j_rotated: "Одноразовый пароль заменён", "The one-time password was replaced";
    j_file_in: "Получен файл: {}", "File received: {}";
    j_file_out: "Забран файл: {}", "File taken: {}";
    j_files: "файлов получено: {}, забрано: {}", "files received: {}, taken: {}";

    // Beside the clock.
    tray_open: "Открыть Vitro", "Open Vitro";
    tray_exit: "Выйти", "Quit";
    tray_waiting: "ждёт подключений", "waiting for connections";
    tray_hint_title: "Vitro продолжает работать", "Vitro keeps running";
    tray_hint: "Окно закрыто, программа ждёт подключений. Значок рядом с часами открывает окно и завершает программу.",
        "The window is closed and the program waits for connections. The icon beside the clock opens the window or quits.";
    note_connected: "К этому компьютеру подключились", "Someone connected to this computer";
    note_connected_from: "Откуда: {}", "From: {}";
    note_trusted: "Новый постоянный доступ", "New permanent access";
    note_trusted_text: "{} теперь подключается без вопроса.", "{} now connects without a question.";
    note_locked: "Слишком много неверных паролей", "Too many wrong passwords";
    note_locked_for: "Подключения закрыты на {} мин.", "Connections are closed for {} min.";
    autostart_failed: "Не получилось изменить автозапуск.", "The autostart setting could not be changed.";

    // Settings: network.
    sec_network: "Связь", "Network";
    port: "Порт", "Port";
    port_desc: "На нём программа ждёт подключения.", "The program waits for connections on it.";
    upnp: "Автоматически запрашивать порт", "Request a temporary port";
    upnp_desc: "Если у роутера есть внешний IPv4, Vitro запрашивает временный порт через NAT-PMP или UPnP.", "Vitro asks your router for a temporary TCP port via NAT-PMP or UPnP if it has a public IPv4.";
    manual: "Порт проброшен вручную", "The port is forwarded by hand";
    manual_desc: "Если порт уже проброшен на этот компьютер, укажите внешний IPv4. Для нестандартного порта допишите его через двоеточие.", "If forwarded, enter the public IPv4. For a custom external port, add a colon and the port number.";
    addr_port: "порт", "port";
    addr_local: "адрес в сети", "local address";
    addr_public: "внешний адрес", "public address";

    // Settings: picture and keyboard.
    sec_session: "Картинка и клавиатура", "Picture and keyboard";
    quality: "Качество картинки", "Picture quality";
    quality_desc: "Чем выше, тем больше нужно скорости интернета.", "The higher it is, the faster the connection has to be.";
    q_low: "Экономно", "Economy";
    q_mid: "Баланс", "Balanced";
    q_high: "Чётко", "Sharp";
    fps: "Кадров в секунду", "Frames per second";
    fps_desc: "Чем больше, тем плавнее; 15 бережёт слабый интернет. Для 120 нужны экраны на 120 Гц и Vitro 0.11 на обоих компьютерах.",
        "More is smoother; 15 is easier on a slow connection. 120 needs 120 Hz screens and Vitro 0.11 on both computers.";
    keyboard: "Клавиатура", "Keyboard";
    keyboard_desc: "«Текст» печатает то, что вы набираете, раскладка на том компьютере не важна. «Клавиши» передаёт сами нажатия, это нужно играм.",
        "\"Text\" types what you type, whatever keyboard layout the other computer has. \"Keys\" sends the key presses themselves, which games need.";
    kb_text: "Текст", "Text";
    kb_keys: "Клавиши", "Keys";
    sound: "Звук", "Sound";
    sound_desc: "Слышать звук того компьютера и отдавать звук этого, когда им управляют.",
        "Hear the sound of the other computer, and pass the sound of this one when it is controlled.";
    clipboard: "Общий буфер обмена", "Shared clipboard";
    clipboard_desc: "Текст, скопированный на одном компьютере, можно вставить на другом.",
        "Text copied on one computer can be pasted on the other.";
    files: "Передача файлов", "File transfer";
    files_desc: "Отправлять и получать файлы во время сеанса. Полученное попадает в папку «Загрузки», в подпапку Vitro.",
        "Send and receive files during a session. What is received goes to Downloads, into the Vitro folder.";
    thumbs: "Картинки недавних компьютеров", "Pictures of recent computers";
    thumbs_desc: "Маленький снимок экрана для списка недавних. Хранится только на этом компьютере.",
        "A small picture of the screen for the list of recent computers. Kept on this computer only.";

    // Settings: look.
    sec_look: "Оформление", "Appearance";
    theme: "Тема", "Theme";
    theme_dark: "Тёмная", "Dark";
    theme_light: "Светлая", "Light";
    language: "Язык", "Language";
    about_desc: "Настройки и журнал лежат в одной папке.", "Settings and the log are kept in one folder.";
    open_folder: "Открыть", "Open";
    recent: "Недавние компьютеры", "Recent computers";
recent_desc: "Коды, имена, картинки и запомненные пароли компьютеров, к которым вы подключались.",
        "Codes, names, pictures and remembered passwords of the computers you have connected to.";
    clear: "Очистить", "Clear";

    // The remote screen.
    disconnect: "Отключиться", "Disconnect";
    fullscreen: "На весь экран", "Full screen";
    exit_fullscreen: "Выйти из полного экрана", "Leave full screen";
    keys: "Клавиши", "Keys";
    waiting_picture: "Жду картинку…", "Waiting for the picture…";
    screen_hidden: "Экран того компьютера сейчас не виден", "That computer's screen cannot be seen right now";
    screen_hidden_why: "Он заблокирован или показывает системный запрос Windows. Картинка вернётся сама, когда экран разблокируют или на запрос ответят.", "It is locked or shows a Windows system prompt. The picture comes back by itself once it is unlocked or the prompt is answered.";
    ms: "мс", "ms";
    fps_unit: "к/с", "fps";
    mbit: "Мбит/с", "Mbit/s";
    k_win: "Меню «Пуск»", "Start menu";
    k_alt_tab: "Переключить окно", "Switch window";
    k_desktop: "Показать рабочий стол", "Show the desktop";
    k_explorer: "Проводник", "File Explorer";
    k_taskmgr: "Диспетчер задач", "Task Manager";
    k_close: "Закрыть окно", "Close the window";
    k_printscreen: "Снимок экрана", "Screenshot";
    k_refresh: "Обновить картинку", "Refresh the picture";
    k_cad: "Экран безопасности", "Security screen";
    files_button: "Файлы", "Files";
    sound_hint_on: "Звук того компьютера включён", "The other computer's sound is on";
    sound_hint_off: "Звук того компьютера выключен", "The other computer's sound is off";
    monitors: "Мониторы", "Monitors";
    monitor_n: "Монитор {}", "Monitor {}";
    monitor_primary: "основной", "primary";
    note_no_sas: "Ctrl+Alt+Del там нажать нельзя: на том компьютере не установлена служба Vitro (доступ к экрану блокировки).",
        "Ctrl+Alt+Del cannot be pressed there: the Vitro service (access to the lock screen) is not set up on that computer.";
    note_files_off: "Файлы сейчас недоступны: на том компьютере передача выключена или его экран заблокирован.",
        "Files are not available now: transfer is switched off on that computer, or its screen is locked.";
    note_no_sound: "Звук того компьютера получить не удалось.", "The sound of that computer could not be captured.";
    note_no_speaker: "На этом компьютере не нашлось устройства, чтобы играть звук.", "This computer has no device to play the sound with.";
    drop_here: "Отпустите, чтобы отправить на {}", "Drop to send to {}";
    drop_folder: "Папки целиком не передаются: упакуйте папку в архив.", "Whole folders are not sent: pack the folder into an archive.";
    files_title: "Файлы", "Files";
    files_send: "Отправить файлы…", "Send files…";
    files_drop_hint: "Файлы можно и просто перетащить в окно.", "Files can also be dragged into the window.";
    files_tab_transfers: "Передачи", "Transfers";
    files_tab_remote: "Тот компьютер", "That computer";
    files_none: "Пока ничего не передавалось.", "Nothing has been transferred yet.";
    files_progress: "{} из {}", "{} of {}";
    files_saved_there: "Сохранён там: {}", "Saved there: {}";
    files_saved_here: "Сохранён: {}", "Saved: {}";
    files_failed: "Не передан", "Not transferred";
    files_cancel: "Отменить", "Cancel";
    files_show: "Показать в папке", "Show in folder";
    files_clear: "Убрать завершённые", "Clear finished";
    files_open_downloads: "Папка загрузок", "Downloads folder";
    files_up: "Вверх", "Up";
    files_loading: "Читаю папку…", "Reading the folder…";
    files_cant_list: "Эту папку прочитать не удалось.", "This folder could not be read.";
    files_download: "Скачать", "Download";
    files_empty_dir: "Папка пуста.", "The folder is empty.";
    files_off: "На том компьютере передача файлов выключена.", "File transfer is switched off on that computer.";
    files_places: "Папки и диски", "Folders and drives";

    // Problems.
    err_empty: "Введите код.", "Enter the code.";
    err_digits: "В коде опечатка: проверьте цифры.", "There is a typo in the code: check the digits.";
    err_length: "В коде IPv4 должно быть 12 или 16 цифр. Код IPv6 скопируйте целиком.", "An IPv4 code has 12 or 16 digits. Copy an IPv6 code in full.";
    err_address: "Не получилось разобрать адрес.", "The address could not be understood.";
    err_no_password: "Введите пароль.", "Enter the password.";
    err_self: "Это код этого же компьютера. Подключаться нужно с другого.", "This is the code of this very computer. Connect from another one.";
    err_no_server: "Коды из 9 цифр устарели. Попросите у друга новый код из окна Vitro.", "Nine-digit codes are obsolete. Ask for a new code from the Vitro window.";
    err_bad_server: "Адрес сервера связи в настройках записан с ошибкой.", "The rendezvous server address in the settings is malformed.";
    err_old_version: "Код старой версии. Обновите Vitro на обоих компьютерах и скопируйте новый код.", "Old code. Update Vitro on both computers and copy a new code.";
    err_radmin: "Сеть Radmin недоступна. Включите «Авто-P2P» на обоих ПК и скопируйте новый код.", "Radmin network unavailable. Enable Auto-P2P on both computers and copy the new code.";
    err_home_code: "Адрес {} доступен только в общей сети. Для интернета включите «Авто-P2P» на обоих ПК и скопируйте новый код.", "Address {} is local. Enable Auto-P2P on both computers and copy the new code.";
    err_unreachable: "Нет прямого соединения. Включите «Авто-P2P» на обоих ПК и введите новый код друга.", "Direct connection failed. Enable Auto-P2P on both computers and enter your friend’s new code.";
    err_relay_down: "Сервер связи не отвечает.", "The rendezvous server does not answer.";
    err_not_found: "Компьютер с таким кодом сейчас не на связи.", "No computer with this code is online right now.";
    err_denied: "Сервер связи не принял ключ.", "The rendezvous server did not accept the key.";
    err_timeout: "Компьютер не ответил вовремя.", "The computer did not answer in time.";
    err_password: "Неверный пароль. Одноразовый пароль после каждого сеанса другой: посмотрите, какой показан на том компьютере сейчас.",
        "Wrong password. A one-time password changes after every session: look which one that computer shows now.";
    err_busy: "К этому компьютеру уже кто-то подключён.", "Someone is already connected to that computer.";
    err_not_trusted: "Этот телефон не получил доверенный доступ. Повторите привязку на ПК.", "This phone is not trusted. Pair it with the PC again.";
    err_device_unavailable: "Привязка недоступна. Откройте Vitro на ПК и задайте постоянный пароль.", "Pairing is unavailable. Open Vitro on the PC and set a permanent password.";
    err_locked: "Слишком много неверных попыток. Подождите несколько минут.", "Too many wrong attempts. Wait a few minutes.";
    err_version: "На компьютерах разные версии программы. Обновите обе.", "The two computers run different versions of the program. Update both.";
    err_declined: "На том компьютере подключение не разрешили.", "The connection was not allowed on that computer.";
    err_broken: "Связь оборвалась во время подключения.", "The link broke while connecting.";
    err_saved_password: "Запомненный пароль больше не подходит. Введите новый.", "The remembered password no longer fits. Enter the new one.";
    err_relay_busy: "Слишком много попыток подряд. Подождите минуту.", "Too many attempts in a row. Wait a minute.";

    n_lost: "Связь с компьютером потеряна.", "The link to the computer was lost.";
    n_host_ended: "Сеанс завершили на том компьютере.", "The session was ended on that computer.";
    n_host_error: "На том компьютере не удалось показать экран.", "That computer could not show its screen.";
    n_too_large: "Экран того компьютера слишком велик для этой видеокарты.", "That computer's screen is too large for this graphics card.";
    n_rotated: "Кто-то несколько раз ввёл неверный пароль. Пароль заменён на новый.",
        "Someone entered a wrong password several times. The password has been replaced with a new one.";
    n_locked: "Слишком много неверных паролей: подключения закрыты на {} мин. Если это не вы, смените пароль.",
        "Too many wrong passwords: connections are closed for {} min. If it was not you, change the password.";
    n_old_password: "Постоянный пароль достался от версии 0.1, которая хранила в файле настроек значение, достаточное для подключения. Теперь хранится только отпечаток, а пароль остался прежним. Если файл настроек мог попасть в чужие руки, задайте пароль заново.",
        "The permanent password comes from version 0.1, which kept in the settings file a value that was enough to connect. Now only a fingerprint is kept, and the password is the same. If the settings file may have got into the wrong hands, set the password again.";
    already_running: "Vitro уже запущена.", "Vitro is already running.";
    no_window: "Не получилось открыть окно программы. Подробности в журнале:", "The program window could not be opened. Details are in the log:";
}

pub fn tr(lang: Lang) -> &'static Tr {
    match lang {
        Lang::Ru => &RU,
        Lang::En => &EN,
    }
}

/// The question shown when someone asks to be let in. `from` is empty for a
/// request that came through the rendezvous server. For a device that showed
/// its code there are two lines: who it is and what the answers mean.
pub fn ask_line(tr: &Tr, q: &Question) -> String {
    let from = q.from.as_str();
    if let Some(computer) = &q.computer {
        let way = match from {
            "" => tr.via_server.to_owned(),
            "Vitro P2P" => tr.ask_way_p2p.to_owned(),
            address => tr.ask_way_address.replace("{}", address),
        };
        // The code stands before the name: a computer calls itself what it
        // likes, and its name must not pass for the code.
        let name = if computer.name.is_empty() { String::new() } else { format!("  ·  «{}»", computer.name) };
        let about = if q.lasting { tr.ask_computer_always } else { tr.ask_computer };
        format!("{} {}{name}  ·  {way}\n{about}", tr.code, card_code(&computer.key))
    } else if let Some(code) = from.strip_prefix("device:") {
        tr.ask_device.replace("{}", code)
    } else if let Some(name) = from.strip_prefix("room:") {
        tr.ask_team.replace("{}", name)
    } else if let Some(addr) = from.strip_prefix("screen:") {
        tr.ask_internet.replace("{}", addr)
    } else if from == "Vitro P2P" {
        tr.ask_p2p.to_owned()
    } else if from.is_empty() {
        tr.ask_text_server.to_string()
    } else {
        tr.ask_text.replace("{}", from)
    }
}

/// Current traffic path, also used by the native Windows status strip.
pub fn path_text(tr: &Tr, path: vitro_core::session::PathKind) -> &'static str {
    use vitro_core::session::PathKind;
    match path {
        PathKind::Direct => tr.path_direct,
        PathKind::Relayed => tr.path_relay,
        PathKind::Pending => tr.path_pending,
    }
}

/// Who is connected right now, for the banner and the sign on the screen.
pub fn active_line(tr: &Tr, peer: &str, from: &str) -> String {
    let from = if from.is_empty() { tr.via_server } else { from };
    let who = if peer.is_empty() { from.to_string() } else { format!("{peer} ({from})") };
    tr.active_text.replace("{}", &who)
}

/// Why the typed code could not be read.
pub fn parse_error(tr: &Tr, why: &str) -> &'static str {
    match why {
        "old version" => tr.err_old_version,
        "empty" => tr.err_empty,
        "check digit" | "number" => tr.err_digits,
        "length" => tr.err_length,
        _ => tr.err_address,
    }
}

pub fn connect_error(tr: &Tr, e: &ConnectError) -> &'static str {
    match e {
        ConnectError::NotTrusted => tr.err_not_trusted,
        ConnectError::DeviceUnavailable => tr.err_device_unavailable,
        ConnectError::NoServer => tr.err_no_server,
        ConnectError::BadServerAddress => tr.err_bad_server,
        ConnectError::Unreachable(_) => tr.err_unreachable,
        ConnectError::Relay(r) => match r {
            RelayError::Unreachable => tr.err_relay_down,
            RelayError::NotFound => tr.err_not_found,
            RelayError::Denied => tr.err_denied,
            RelayError::Timeout => tr.err_timeout,
            RelayError::Busy => tr.err_relay_busy,
            RelayError::Taken | RelayError::Protocol => tr.err_broken,
        },
        ConnectError::Handshake(h) => match h {
            HsError::BadPassword => tr.err_password,
            HsError::Busy => tr.err_busy,
            HsError::Locked => tr.err_locked,
            HsError::Version => tr.err_version,
            HsError::Declined => tr.err_declined,
            HsError::Io(_) | HsError::Protocol(_) => tr.err_broken,
        },
    }
}

/// A size the way people read it: "812 КБ", "1.4 ГБ".
pub fn size_text(tr: &Tr, bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    let (value, unit) = if bytes < 1024 {
        return format!("{bytes} {}", tr.unit_b);
    } else if b < K * K {
        (b / K, tr.unit_kb)
    } else if b < K * K * K {
        (b / (K * K), tr.unit_mb)
    } else {
        (b / (K * K * K), tr.unit_gb)
    };
    if value >= 100.0 {
        format!("{value:.0} {unit}")
    } else {
        format!("{value:.1} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size_text(&EN, 0), "0 B");
        assert_eq!(size_text(&EN, 1023), "1023 B");
        assert_eq!(size_text(&EN, 1024), "1.0 KB");
        assert_eq!(size_text(&EN, 150 * 1024), "150 KB");
        assert_eq!(size_text(&EN, 5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(size_text(&RU, 3 * 1024 * 1024 * 1024), "3.0 ГБ");
        assert_eq!(size_text(&EN, u64::MAX), "17179869184 GB");
    }

    /// A text with a place for a value must have it in both languages, or
    /// the value would silently not be shown in one of them.
    #[test]
    fn both_languages_have_the_same_places() {
        macro_rules! same {
            ($($name:ident),*) => {$(
                assert_eq!(RU.$name.matches("{}").count(), EN.$name.matches("{}").count(), stringify!($name));
            )*};
        }
        same!(ask_text, active_text, n_locked, files_progress, files_saved_there, files_saved_here, drop_here, note_locked_for, j_locked);
        same!(j_started, j_ended, j_wrong, j_declined, j_file_in, j_file_out, j_files, news_sessions, news_last, news_wrong);
        same!(ask_device, phone_revoked, phone_revoke_failed, ask_way_address, own_code, own_code_asked, note_trusted_text, j_trusted);
        same!(computer_allowed, computer_revoked, computer_failed);
    }

    fn question(from: &str) -> Question {
        Question { id: 81, from: from.into(), computer: None, lasting: false }
    }

    #[test]
    fn trust_is_reserved_for_a_device_prompt_in_both_languages() {
        use crate::platform::SignAct;
        for tr in [&RU, &EN] {
            let phone = question("device:FA012-B3456");
            let lines = ask_line(tr, &phone);
            assert!(lines.lines().next().unwrap().contains("FA012-B3456"));
            assert_eq!(lines.lines().count(), 2);
            assert!(SignAct::answers(tr, &phone) == [(tr.trust_phone, SignAct::Trust(81)), (tr.decline, SignAct::Decline(81))]);
            for other in ["room:device:FA012-B3456", "screen:127.0.0.1", "Vitro P2P", "127.0.0.1", ""] {
                let q = question(other);
                assert!(SignAct::answers(tr, &q) == [(tr.allow, SignAct::Allow(81)), (tr.decline, SignAct::Decline(81))]);
                assert_eq!(ask_line(tr, &q).lines().count(), 1);
            }
        }
    }

    #[test]
    fn a_computer_is_asked_about_by_its_code_and_always_is_there_only_if_it_counts() {
        use crate::platform::SignAct;
        use vitro_core::devices::Card;
        let key = [7; 32];
        let code = card_code(&key);
        for tr in [&RU, &EN] {
            for (from, way) in [("Vitro P2P", tr.ask_way_p2p), ("", tr.via_server), ("203.0.113.7", "203.0.113.7")] {
                // A name that tries to look like a code and like an answer.
                let name = "Код 00000-00000 {}";
                let mut q = Question { computer: Some(Card { key, name: name.into() }), ..question(from) };
                let text = ask_line(tr, &q);
                let (who, about) = text.split_once('\n').unwrap();
                assert!(who.starts_with(&format!("{} {code}", tr.code)) && who.contains(name) && who.ends_with(way), "{who}");
                assert_eq!(about, tr.ask_computer);
                assert!(SignAct::answers(tr, &q) == [(tr.allow, SignAct::Allow(81)), (tr.decline, SignAct::Decline(81))]);
                q.lasting = true;
                assert!(ask_line(tr, &q).ends_with(tr.ask_computer_always));
                let three = [(tr.allow, SignAct::Allow(81)), (tr.allow_always, SignAct::Trust(81)), (tr.decline, SignAct::Decline(81))];
                assert!(SignAct::answers(tr, &q) == three);
            }
            let nameless = Question { computer: Some(Card { key, name: String::new() }), ..question("") };
            assert!(!ask_line(tr, &nameless).contains('«'));
        }
    }
}
