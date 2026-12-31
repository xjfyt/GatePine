# 1Panel 建站与证书管理

> **维护提示** — 站点向导、证书绑定和服务复用行为变化时复核
> **最后验证** — 2026-12-31

## 一、参考行为

[1Panel v2 创建网站指南](https://1panel-dev.github.io/docs/v2/user_manual/websites/website_create/)按反向代理和静态网站等使用场景组织表单。参考的实现版本为 [v2.6.1 建站页面](https://github.com/1Panel-dev/1Panel/blob/v2.6.1/frontend/src/views/website/website/create/index.vue)。这使用户可以先选择用途，再填写对应字段。

## 二、实现与差异

2026-12-31 核对 `web/src/components/net/SiteWizard.vue` 和 `web/src/components/ops/Certificates.vue`。GatePine 允许在同一域名下组合前端和接口。向导复用已有服务或按上游地址生成服务，站点列表由路由按监听器和域名归组。HTTPS 监听引用已导入的证书，域名归属和证书覆盖范围分别核对。删除站点中的路由后，共享服务和监听器仍可复用。

验证时先创建混合站点，再从路由页修改接口前缀。返回站点页应能看到相同的修改。替换证书后需发布配置，并从客户端复核握手证书。
