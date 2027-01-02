// 首屏之前就按设置里选的主题（muliao.theme：system/light/dark，没选过即跟随系统）定下亮暗，免得闪；选跟随系统时跟着系统变。
// 不能写在页面里：内容安全策略不许内联脚本。设置页改了主题后调 window.muliaoTheme() 重新应用。
const dark = matchMedia('(prefers-color-scheme: dark)')
const apply = () => {
  const chosen = (localStorage.getItem('muliao.theme') || '').toLowerCase()
  const on = chosen === 'dark' || chosen === 'light' ? chosen : dark.matches ? 'dark' : 'light'
  const off = on === 'dark' ? 'light' : 'dark'
  document.documentElement.classList.add(on)
  document.documentElement.classList.remove(off)
  document.documentElement.setAttribute('data-theme', on)
  document.querySelector('meta[name=theme-color]')?.setAttribute('content', on === 'dark' ? '#181f38' : '#ffffff')
}
apply()
dark.addEventListener('change', apply)
window.muliaoTheme = apply
