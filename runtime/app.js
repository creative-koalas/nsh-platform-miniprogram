// Entry point of a Native Shell WeChat Mini Program (`nsh-platform-miniprogram`).
// Forwards Mini Program foreground/background lifecycle events to the running
// NSH engine and wires WeChat's `UpdateManager` for hot version rollouts.

'use strict'

const { running } = require('./nsh/nsh-mp.js')

/* global App, wx */
App({
  onLaunch() {
    if (typeof wx !== 'undefined' && typeof wx.getUpdateManager === 'function') {
      const manager = wx.getUpdateManager()
      manager.onUpdateReady(() => {
        wx.showModal({
          title: 'Update Available',
          content: 'A new version is ready. Restart now to apply it?',
          success(res) {
            if (res && res.confirm) manager.applyUpdate()
          },
        })
      })
    }
  },

  onShow() {
    const app = running()
    if (app && typeof app.lifecycle === 'function') app.lifecycle('active')
  },

  onHide() {
    const app = running()
    if (app && typeof app.lifecycle === 'function') app.lifecycle('background')
  },
})
