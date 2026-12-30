// A page of the NSH app. The first page starts the engine (`nsh/nsh-mp.js`)
// and keeps `root` up to date; pushed stack screens open this page with
// `?screen=<id>` so WeChat's native navigation bar and back gestures work.

'use strict'

const { start, running } = require('../../nsh/nsh-mp.js')

/* global Page */
Page({
  data: { root: { id: 1, c: [] }, ov: [], screen: false },

  onLoad(query) {
    if (query && query.screen) {
      this.screen = Number(query.screen)
      this.app = running()
      this.setData({ screen: true })
      if (this.app) this.app.attach(this, this.screen)
      return
    }
    start(this)
      .then((app) => {
        this.app = app
      })
      .catch((error) => console.error('nsh: the app did not start', error))
  },

  onUnload() {
    if (!this.app) return
    if (this.screen != null) this.app.detach(this.screen)
    else this.app.stop()
  },

  onNsh(e) {
    if (!this.app) return
    const { kind, id, x, y, text } = e.detail
    if (kind === 'scroll') this.app.scroll(id, x, y)
    else if (kind === 'onChangeText' || kind === 'onSubmitEditing') this.app.text(id, kind, text)
    else this.app.event(id, kind)
  },
})
