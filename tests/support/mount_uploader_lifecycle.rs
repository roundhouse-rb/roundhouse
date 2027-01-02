//! The app and the script the CRuby and the Spinel run of a mounted uploader share, and what both print.

pub const LIFECYCLE: &str = include_str!("mount_uploader_lifecycle.rb");

pub const LIFECYCLE_APP: &[(&str, &str)] = &[
    ("config/routes.rb", "Rails.application.routes.draw do\n  resources :images, only: [:create]\nend\n"),
    ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
    (
        "app/controllers/images_controller.rb",
        r##"class ImagesController < ApplicationController
  skip_forgery_protection

  def create
    @image = Image.new(image_params)
    if @image.save
      render plain: "#{@image[:image]} #{@image.image.thumb.url}"
    else
      render plain: @image.errors.full_messages.join("; "), status: :unprocessable_entity
    end
  end

  def update
    @image = Image.find(params[:id])
    @image.update(image_params)
    head :ok
  end

  private

  def image_params
    params.require(:image).permit(:image, :image_cache, :remove_image)
  end
end
"##,
    ),
    ("app/models/image.rb", "class Image < ApplicationRecord\n  mount_uploader :image, ImageUploader\n  validates :image, presence: true\nend\n"),
    (
        "app/uploaders/image_uploader.rb",
        r#"class ImageUploader < CarrierWave::Uploader::Base
  storage :file

  def store_dir
    "uploads/#{model.id}"
  end

  def extension_allowlist
    %w(jpg png)
  end

  process :mark
  version :thumb do
    process resize_to_fit: [10, 20], if: :small?
  end
  version :large, unless: :small? do
    process :mark
  end

  def mark
    raise CarrierWave::ProcessingError, "is broken" if current_path.end_with?("broken.png")
    append("+mark")
  end

  def resize_to_fit(width, height)
    append("+#{width}x#{height}")
  end

  def small?(file)
    file.size < 100
  end

  def append(text)
    File.write(current_path, File.read(current_path) + text)
  end
end
"#,
    ),
];

pub const LIFECYCLE_OUTPUT: &str = r#"valid=true saved=true column=My_Pic.png
url=/uploads/1/My_Pic.png thumb=/uploads/1/thumb_My_Pic.png thumb_made=DATA+mark+10x20
stored=/uploads/1/My_Pic.png /uploads/1/thumb_My_Pic.png
text field: saved=false errors=Image can't be blank
path: present=false
nil: valid=false
refused: saved=false errors=Image You are not allowed to upload "exe" files, allowed types: jpg, png,Image can't be blank
broken: saved=false errors=Image is broken,Image can't be blank
cache: saved=true column=kept.png
destroyed: stored=/uploads/1/My_Pic.png /uploads/1/thumb_My_Pic.png
replaced: column=My_Pic(2).png stored=/uploads/1/My_Pic(2).png /uploads/1/thumb_My_Pic(2).png
reloaded: url=/uploads/1/My_Pic(2).png
dup: saved=true column=My_Pic_2_.png original=My_Pic(2).png
kept: column="My_Pic(2).png"
remove: saved=true column=nil stored=
tmp=1
"#;
