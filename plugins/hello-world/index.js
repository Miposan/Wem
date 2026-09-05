;(function() {
  __wemPlugin({
    name: 'hello-world',
    activate: function(ctx) {
      ctx.registerPanel({
        id: 'hello',
        title: '示例',
        mount: function(el) {
          el.innerHTML = '<div style="padding:16px;font-family:sans-serif">' +
            '<h3 style="margin:0 0 8px;color:#333">Hello from plugin!</h3>' +
            '<p style="margin:0;color:#666;font-size:14px">插件系统工作正常。</p>' +
            '<p style="margin:8px 0 0;color:#999;font-size:12px">插件名: ' + ctx.pluginName + '</p>' +
            '</div>'
          return function() { el.innerHTML = '' }
        }
      })

      ctx.registerCommand({
        name: '/hello',
        description: '显示示例插件的问候',
        handler: function() {
          console.log('[hello-world] 命令执行')
          alert('Hello from ' + ctx.pluginName + '!')
        }
      })
    },
    deactivate: function() {
      console.log('[hello-world] 已卸载')
    }
  })
})()
