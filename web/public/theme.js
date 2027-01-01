// 首屏之前就定下亮暗，免得闪；之后跟着系统变。不能写在页面里：内容安全策略不许内联脚本。
const dark = matchMedia('(prefers-color-scheme: dark)')
const apply = () => {
  const [on, off] = dark.matches ? ['dark', 'light'] : ['light', 'dark']
  document.documentElement.classList.add(on)
  document.documentElement.classList.remove(off)
  document.documentElement.setAttribute('data-theme', on)
}
apply()
dark.addEventListener('change', apply)
