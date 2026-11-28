// Puente entre el TPV web y la aplicación de escritorio.
//
// Expone `window.electron` con la misma forma que el preload de la versión de
// Electron, para que el TPV web funcione igual con las dos: imprimir, listar
// impresoras, el log del proceso principal y la actualización. Por debajo
// llama a los comandos de Tauri.
//
// Se inyecta antes que cualquier script de la página, en cada navegación.
(function () {
  'use strict';
  if (window.electron && window.electron.__tauri) return;

  var PROD_ORIGIN = 'https://apptpv.asoft.es';
  var VERSION = '__TPV_VERSION__';
  var MIGRATION = __TPV_MIGRATION__;

  function internals() {
    var t = window.__TAURI_INTERNALS__;
    if (!t) throw new Error('El puente de la aplicación de escritorio no está disponible');
    return t;
  }

  function invoke(cmd, args) {
    try {
      return internals().invoke(cmd, args || {});
    } catch (e) {
      return Promise.reject(e);
    }
  }

  // Igual que en Electron: la suscripción resuelve a una función asíncrona
  // que la deshace.
  function listen(event, cb) {
    var handler;
    try {
      handler = internals().transformCallback(function (e) {
        try { cb(e.payload); } catch (err) { console.error(err); }
      });
    } catch (e) {
      return Promise.reject(e);
    }
    return invoke('plugin:event|listen', { event: event, target: { kind: 'Any' }, handler: handler })
      .then(function (eventId) {
        return function () {
          return invoke('plugin:event|unlisten', { event: event, eventId: eventId }).catch(function () {});
        };
      });
  }

  window.electron = {
    __tauri: true,
    version: VERSION,
    getPrinters: function () { return invoke('get_printers'); },
    printTicket: function (data, options) {
      return invoke('print_ticket', { data: data || [], options: options || {} });
    },
    retryLoad: function () { return invoke('retry_load'); },
    updater: {
      getState: function () { return invoke('updater_get_state'); },
      start: function () { return invoke('updater_start'); },
      install: function () { return invoke('updater_install'); },
      finish: function () { return invoke('updater_finish'); },
      check: function () { return invoke('updater_check'); },
      subscribe: function (cb) {
        return listen('updater:state', cb).then(function (off) {
          // Electron mandaba el estado actual nada más suscribirse.
          invoke('updater_get_state').then(cb).catch(function () {});
          return off;
        });
      },
    },
    mainLog: {
      get: function () { return invoke('main_log_get'); },
      subscribe: function (cb) { return listen('main-log:entry', cb); },
    },
  };

  if (location.origin !== PROD_ORIGIN) return;

  // Ajustes de la instalación de Electron (impresora, sesión, tienda...): se
  // copian una sola vez, sin pisar nada que ya exista en esta instalación.
  if (MIGRATION) {
    try {
      if (!localStorage.getItem('__tpvMigrated')) {
        Object.keys(MIGRATION).forEach(function (key) {
          if (localStorage.getItem(key) === null) localStorage.setItem(key, MIGRATION[key]);
        });
        localStorage.setItem('__tpvMigrated', '1');
      }
      invoke('migration_done').catch(function () {});
    } catch (e) {
      console.warn('No se han podido recuperar los ajustes anteriores', e);
    }
  }

  // Vigilancia de la carga. Que la página conteste es lo que le dice al
  // proceso principal que el TPV ha arrancado; si lo que llega no es el TPV
  // (una página de error del servidor) o se queda en blanco, se avisa para
  // que enseñe la pantalla de error con el botón de reintentar.
  function report(code, message) {
    invoke('report_load_error', { code: code, message: message }).catch(function () {});
  }

  document.addEventListener('DOMContentLoaded', function () {
    if (!document.getElementById('root')) {
      report('NO_APP', 'El servidor no ha devuelto la aplicación del TPV');
      return;
    }
    invoke('page_alive').catch(function () {});
  });

  window.addEventListener('load', function () {
    setTimeout(function () {
      var b = document.body;
      if (!b) return report('BLANK', 'La página se cargó pero se quedó en blanco');
      if (b.textContent.trim()) return;
      if (b.querySelector('img, svg, canvas, video, picture, iframe')) return;
      report('BLANK', 'La página se cargó pero se quedó en blanco');
    }, 8000);
  });
})();
