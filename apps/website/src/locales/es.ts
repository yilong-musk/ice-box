// SPDX-License-Identifier: GPL-3.0-or-later

import type { MarketingKey } from "./en";

export const es: Record<MarketingKey, string> = {
  "head.title": "ice-box — la mejor sing-box GUI",
  "head.description":
    "ice-box es un cliente proxy ligero para macOS, Windows, Linux y Android: fácil de configurar, rápido al iniciar, de bajo consumo y preparado para agentes mediante MCP.",
  "nav.languageAria": "Elegir idioma",
  "nav.themeToLight": "Cambiar a modo claro",
  "nav.themeToDark": "Cambiar a modo oscuro",
  "nav.features": "Funciones",
  "nav.agent": "Agente",
  "nav.download": "Descargar",
  "hero.release": "{version} ya está disponible",
  "hero.title": "La mejor <span class=\"accent\">sing-box GUI</span>",
  "hero.subtitle":
    "Un cliente proxy ligero para macOS, Windows, Linux y Android. Importa una suscripción, elige un nodo y activa el interruptor. Funciona sin estorbar, y tu agente puede colaborar contigo mediante MCP.",
  "hero.installer": "Descarga gratuita",
  "hero.installerPlatform": "Descargar para {platform}",
  "hero.tryDemo": "Probar la demo en vivo",
  "hero.platforms": "macOS · Windows · Linux · Android",
  "demo.windowBar": "demo del producto en vivo",
  "demo.iframeTitle": "Demo en vivo de la app de escritorio ice-box",
  "demo.updateNotInstalled":
    "Esta es la demostración en vivo, por lo que la actualización no se instala. Descarga la aplicación real en la sección de descargas.",
  "features.kicker": "Funciones",
  "features.title": "Todo lo que necesitas, siempre a mano",
  "features.body":
    "Desde importar una suscripción hasta rastrear una conexión, las tareas diarias están a solo uno o dos clics.",
  "features.groupDaily": "Día a día",
  "features.groupBackground": "En segundo plano",
  "features.subs.title": "Suscripciones",
  "features.subs.body":
    "Detecta sing-box JSON, Clash y enlaces compartidos automáticamente, y también importa configuraciones locales. En escritorio, las suscripciones se actualizan solas, con el tráfico restante y el vencimiento a la vista.",
  "features.routing.title": "Enrutamiento",
  "features.routing.body":
    "Cambia entre Reglas, Global y Directo cuando quieras. Activa o desactiva cada regla de suscripción por separado y añade tus propias reglas encima.",
  "features.nodes.title": "Nodos",
  "features.nodes.body":
    "Elige una salida para cada grupo de estrategia, prueba la latencia de un nodo o de toda una lista y fija tus favoritos.",
  "features.connections.title": "Conexiones",
  "features.connections.body":
    "En escritorio (macOS, Windows y Linux), consulta cada conexión activa: su destino, la regla coincidente, la salida y el tráfico. Búscalas, ordénalas o ciérralas en un clic.",
  "features.capture.title": "Captura",
  "features.capture.body":
    "Usa el proxy del sistema o TUN en escritorio. En Android, ice-box funciona como una VPN del sistema con enrutamiento por app: seguir reglas, proxy, directo o bloquear.",
  "features.tray.title": "Bandeja",
  "features.tray.body":
    "Inicia o detén el proxy y cambia de modo, suscripción o salida sin abrir la ventana. En macOS, la barra de menús también muestra el tráfico en vivo.",
  "features.upkeep.title": "Mantenimiento sin esfuerzo",
  "features.upkeep.body":
    "Inicio automático al iniciar sesión, actualizaciones en la app verificadas por firma, tráfico y memoria en tiempo real en Inicio, 16 idiomas con soporte RTL completo y temas claro y oscuro.",
  "agent.kicker": "Compatible con agentes",
  "agent.title": "Tu agente trabaja en la misma sesión que tú",
  "agent.body":
    "La app de escritorio incluye un servicio MCP local opcional. Actívalo y entrega la configuración a tu agente: podrá consultar el estado, cambiar modos y nodos, gestionar suscripciones y reglas e inspeccionar conexiones sobre los mismos datos que ves en la ventana.",
  "agent.point1": "Sin procesos extra en segundo plano ni directorios de datos duplicados",
  "agent.point2": "Tú y tu agente ven al instante los cambios del otro",
  "agent.point3": "Desactivado por defecto y escucha únicamente en este equipo",
  "agent.terminalTitle": "Sesión del agente",
  "agent.prompt": "Cambia al modo Global y muéstrame las conexiones con más tráfico",
  "agent.reply":
    "Cambiado a Global. De 8 conexiones, googlevideo.com (YouTube) es la de mayor tráfico, enrutada por Los Angeles / edge-03.",
  "phoneDemo.iframeTitle": "Demo en vivo de la app Android ice-box",
  "download.kicker": "Descargar",
  "download.title": "Elige tu plataforma",
  "download.body": "Los instaladores están alojados en GitHub Releases. No requiere registro.",
  "download.tabListAria": "Elegir sistema operativo",
  "download.actionPlatform": "Descargar para {platform}",
  "download.yours": "Este dispositivo",
  "download.allReleases": "Ver todas las versiones y el registro de cambios",
  "download.macos.name": "macOS",
  "download.macos.kind": "Apple Silicon",
  "download.macos.requires": "macOS 12 o posterior",
  "download.macos.note":
    "Si macOS indica que no se puede verificar al desarrollador al abrirla por primera vez, permite la app en Ajustes del Sistema → Privacidad y seguridad.",
  "download.windows.name": "Windows",
  "download.windows.kind": "64 bits",
  "download.windows.requires": "Windows 10 o posterior",
  "download.windows.note":
    "Se instala para el usuario actual sin permisos de administrador. SmartScreen puede pedirte confirmación.",
  "download.linux.name": "Linux",
  "download.linux.requires": "Ubuntu 22.04+ y distribuciones modernas",
  "download.linux.note":
    "AppImage incluye actualizaciones firmadas en la app; .deb se actualiza mediante el gestor de paquetes. El proxy del sistema es compatible con GNOME/KDE; TUN usa systemd y Polkit.",
  "download.linux.archAria": "Elegir arquitectura de Linux",
  "download.linux.appimageAction": "Descargar AppImage",
  "download.linux.debAction": "Descargar .deb",
  "download.android.name": "Android",
  "download.android.kind": "arm64",
  "download.android.requires": "Android 14 o posterior",
  "download.android.note":
    "Todavía no está en ninguna tienda de aplicaciones. Cuando Android lo solicite, permite las instalaciones desde esta fuente.",
  "cli.title": "Déjalo por completo en manos de tu agente",
  "download.cli.subtitle":
    "CLI y demonio sin interfaz gráfica para macOS, Windows y Linux — diseñados para agentes, servidores y scripts.",
  "download.cli.shellAria": "Elegir comando de instalación de CLI",
  "download.cli.copy": "Copiar",
  "download.cli.copied": "Copiado",
  "download.cli.archives": "Archivos directos",
  "download.cli.docs": "Documentación CLI",
  "footer.source": "Código fuente",
  "footer.releases": "Versiones",
  "footer.changelog": "Registro de cambios",
  "footer.license": "Bajo licencia GPL-3.0-or-later",
};
