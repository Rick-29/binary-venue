# Disclaimer

**Read this before you build, run or modify binary-venue. By using the
software, you accept every point below.**

This notice adds to the [MIT License](LICENSE). It does not replace it. The
license already provides the software "AS IS", without warranty of any kind,
and excludes the authors' liability. This page spells out what that means
for a tool that can move money on a trading account.

## 1. What this project is

binary-venue is **unofficial software, published openly for research
and education**. It connects to platforms that publish no public API for
automation. To do that, it uses their private web protocols, as the
community library
[`binary_options_tools`](https://crates.io/crates/binary_options_tools)
reverse-engineers them, and a session token copied out of your own browser.

Treat it as a **security and protocol research tool**: a way to study
how these platforms work, and a template for building Chipa venues. It
is not a finished trading product, and it is not a service.

- It is **not affiliated with, endorsed by, or supported by** Pocket Option
  or any other platform it connects to. All trademarks belong to their
  owners.
- It can stop working at any moment, whenever a platform changes its
  private protocol.

## 2. You use it entirely at your own risk

The authors and contributors are **not responsible** for anything that
happens because you used, modified or distributed this software. That
includes, but is not limited to:

- **Money lost** while trading, whether to market moves, bugs, latency,
  missed or duplicated orders, wrong settlements, outages, or anything else.
- **Accounts that are restricted, suspended, banned or closed**, and balances
  that are withheld or confiscated, because a platform detected automation
  or decided its terms were broken.
- **Credentials that leak or are misused.** The session token you give the
  server grants full control of your account. Keeping it safe is your job.
- Any **legal, regulatory or tax consequence** in your jurisdiction.
- Any loss of data, profit, opportunity or time, and any direct, indirect,
  incidental or consequential damage of any kind.

**Trading binary options is high-risk, and most retail traders lose
money.** Nothing in this repository is financial, investment or legal
advice.

## 3. Your responsibilities

By using this software you confirm that:

1. You have read and accept the **terms of service** of every platform you
   connect it to. Many of them **forbid automated trading or unofficial
   clients**. Breaking them is your decision, and your responsibility alone.
2. You use it only with **accounts and credentials that are your own**, or
   that you are explicitly authorised to use.
3. Using it is **legal where you live**.
4. You will **test on a demo account** first, and you understand what every
   command does before you put real money behind it.

## 4. Other uses

The project is published for research and education. If you use it for
anything else (live trading, commercial services, other people's accounts,
or any purpose that breaks a platform's terms or the law), you do so on
your own. The authors and contributors accept **no responsibility** for
that use or its consequences, and do not support it.

## 5. No support obligation

Issues and pull requests are welcome (see [CONTRIBUTING.md](CONTRIBUTING.md)),
but nobody is obliged to answer them, fix anything, or keep the software
working.

---

*If you do not agree with this disclaimer, do not use the software.*
