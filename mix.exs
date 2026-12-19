defmodule Quill.MixProject do
  use Mix.Project

  def project do
    [app: :quill, version: "0.2.0", elixir: "~> 1.18", deps: [{:rustler, "~> 0.36.0"}]]
  end

  def application do
    [extra_applications: [:logger, :crypto, :ssl, :public_key]]
  end
end
