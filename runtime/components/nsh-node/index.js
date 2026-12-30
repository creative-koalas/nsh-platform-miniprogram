// Recursive NSH view component (`nsh-node`): renders layout frames, styles,
// canvas drawings, text runs, inputs, images, videos, and scroll views.

'use strict'

/* global Component */
Component({
  options: { addGlobalClass: false },
  properties: { node: Object, page: Boolean },
  methods: {
    send(detail) {
      this.triggerEvent('nsh', detail, { bubbles: true, composed: true })
    },
    onTap() {
      this.send({ kind: 'onPress', id: this.data.node.id })
    },
    onLongPress() {
      this.send({ kind: 'onLongPress', id: this.data.node.id })
    },
    onTouchStart() {
      this.send({ kind: 'onPressIn', id: this.data.node.id })
    },
    onTouchEnd() {
      this.send({ kind: 'onPressOut', id: this.data.node.id })
    },
    onInput(e) {
      this.send({ kind: 'onChangeText', id: this.data.node.id, text: e.detail.value })
    },
    onConfirm(e) {
      this.send({ kind: 'onSubmitEditing', id: this.data.node.id, text: e.detail.value })
    },
    onFocus() {
      this.send({ kind: 'onFocus', id: this.data.node.id })
    },
    onBlur() {
      this.send({ kind: 'onBlur', id: this.data.node.id })
    },
    onScroll(e) {
      this.send({
        kind: 'scroll',
        id: this.data.node.id,
        x: e.detail.scrollLeft,
        y: e.detail.scrollTop,
      })
    },
    onVideoEnded() {
      this.send({ kind: 'onEnd', id: this.data.node.id })
    },
    onVideoError() {
      this.send({ kind: 'onError', id: this.data.node.id })
    },
  },
})
